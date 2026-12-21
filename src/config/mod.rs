//! 配置类型与加载（原 `model/config.rs`，按 docs/platform-refactor/03-模块设计.md 第 9 节拆分）。

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub use routes::{CompiledRoutes, RouteConfig, RoutesConfig};

pub use prefix_tool_plus::{
    PrefixToolPlusCachePolicy, SelectedUsageShaping, SuppressedCreationTarget, UsageFieldShaping,
    UsageShapingProfile,
};
pub use prompt_injection::{
    InjectionId, PromptInjectionConfig, ResolvedInjections, RouteFeatureSet, RouteFeaturesConfig,
};

pub mod arg;
pub mod prefix_tool_plus;
pub mod prompt_injection;
pub mod routes;
pub mod runtime;

mod accounts;
mod admission;
mod cache_policy;
mod defaults;
mod infra;
mod legacy;
mod model_mapping;
mod reported_usage;
mod route_features;

#[allow(unused_imports)]
pub use accounts::*;
pub use admission::*;
pub use cache_policy::*;
pub use defaults::*;
pub use infra::*;
pub use legacy::*;
pub use model_mapping::*;
pub use reported_usage::*;
pub use route_features::*;

/// KNA 应用配置
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(skip)]
    pub compiled_routes: Option<std::sync::Arc<CompiledRoutes>>,
    /// Runtime config migration marker persisted in PgSQL.
    ///
    /// File configs loaded through `Config::load` are treated as current so
    /// explicit operator choices are not rewritten as legacy defaults.
    #[serde(default)]
    pub runtime_config_migration_version: u32,

    /// PgSQL 配置。服务启动必须可连接；首次启动可从配置文件 bootstrap 运行配置和凭据。
    #[serde(default)]
    pub postgres: PostgresConfig,

    /// Redis 配置。用于运行时缓存、锁和后续跨实例调度状态。
    #[serde(default)]
    pub redis: RedisConfig,

    /// Optional Redis fault domain for usage summaries, statistics, Admin caches, and cleanup.
    ///
    /// This endpoint must not resolve to the same Redis network authority as `redis`: logical
    /// databases and key prefixes still share one Redis event loop and do not isolate scheduler
    /// latency from observability work. When omitted, observability remains PostgreSQL/local-only
    /// and must never fall back to the business Redis.
    #[serde(default = "default_observability_redis_config")]
    pub observability_redis: RedisConfig,

    #[serde(default = "default_host")]
    pub host: String,

    #[serde(default = "default_port")]
    pub port: u16,

    #[serde(default)]
    pub api_key: Option<String>,

    /// 额外的客户端调用 API Key。
    ///
    /// `apiKey` 保留为历史主 Key；运行时实际允许的调用 Key 为
    /// `apiKey + apiKeys` 规范化后的集合。
    #[serde(default)]
    pub api_keys: Vec<String>,

    #[serde(default = "default_tls_backend")]
    pub tls_backend: TlsBackend,

    /// HTTP 代理地址（可选）
    /// 支持格式: http://host:port, https://host:port, socks5://host:port, socks5h://host:port
    #[serde(default)]
    pub proxy_url: Option<String>,

    /// 代理认证用户名（可选）
    #[serde(default)]
    pub proxy_username: Option<String>,

    /// 代理认证密码（可选）
    #[serde(default)]
    pub proxy_password: Option<String>,

    /// Admin API 密钥（可选，启用 Admin API 功能）
    #[serde(default)]
    pub admin_api_key: Option<String>,

    /// 已认证请求 API Key 的单实例 `/messages` admission 控制。
    ///
    /// 缺少整个字段的旧配置采用保守默认值；RPM 与并发均为 0 时关闭准入限制。
    /// Queue 只修饰并发等待，无独立 enabled 语义，并在无效组合中规范化为 0/0。
    #[serde(default, deserialize_with = "deserialize_default_on_null")]
    pub request_admission: RequestAdmissionConfig,

    /// Managed request API Keys. This is additive to the legacy `apiKey` and
    /// `apiKeys` fields; legacy keys remain valid and inherit the global
    /// `requestAdmission` policy unless an override is explicitly present.
    #[serde(default)]
    pub request_api_key_policies: Vec<RequestApiKeyPolicy>,

    /// 首个上游内容到达前，最多静默保留多少秒（0–60，默认 15）。
    ///
    /// 窗口内不向客户端写任何字节，以便上游失败时无感换号重试；超过窗口仍无输出时，
    /// 先发出 message_start 并开始保活，此后不再做首输出前换号。0 表示一直保留到首个输出。
    #[serde(default = "default_stream_pre_output_hold_secs")]
    pub stream_pre_output_hold_secs: u64,

    /// 单个下游 Messages 请求允许发出的推理上游 HTTP 请求硬上限。
    ///
    /// 首输出前流重试、payload 重试和账号 failover 共享这一预算。
    /// 该值与账号数量无关。
    #[serde(default = "default_inference_upstream_max_attempts")]
    pub inference_upstream_max_attempts: u32,

    /// 代理写进上游请求的提示词：每一项的全局默认、可编辑文本和按路由的显式设置。
    #[serde(default)]
    pub prompt_injection: PromptInjectionConfig,

    /// 按路由控制的功能（`-thinking` 模型名、thinking 触发、历史清洗）。
    #[serde(default)]
    pub route_features: RouteFeaturesConfig,

    /// Anthropic 兼容 profile（默认 claude-code）。
    #[serde(default = "default_compat_profile")]
    pub compat_profile: CompatProfile,

    /// 全局模型映射：只有显式规则，不做自动转换。
    #[serde(default)]
    pub model_mapping: ModelMappingConfig,

    /// 本地 prompt-cache 模拟的目标 cache read 中心比例。
    ///
    /// 对 high-cache 生效；读取仍必须命中同一凭据、
    /// 会话、模型下已创建过的缓存前缀，不会凭空制造 cache read。实际比例会
    /// 围绕该值做小范围确定性浮动，避免每次都精确落在同一个百分比。
    #[serde(default = "default_prompt_cache_target_read_ratio")]
    pub prompt_cache_target_read_ratio: f64,

    /// high-cache 模拟专用的 total input 放大倍数。
    ///
    /// 只影响本地 high-cache usage 模拟，不影响真实上游缓存。
    #[serde(default = "default_prompt_cache_token_scale")]
    pub prompt_cache_token_scale: f64,

    /// high-cache 模拟 total input 的上限。
    ///
    /// 触顶时会按稳定 fingerprint 做确定性 soft-cap 抖动，避免每次固定卡在上限。
    #[serde(default = "default_prompt_cache_max_simulated_input_tokens")]
    pub prompt_cache_max_simulated_input_tokens: i32,

    /// high-cache 模拟触顶 soft-cap 的最小扣减 token。
    #[serde(default = "default_prompt_cache_cap_jitter_min_tokens")]
    pub prompt_cache_cap_jitter_min_tokens: i32,

    /// high-cache 模拟触顶 soft-cap 的最大扣减 token。
    #[serde(default = "default_prompt_cache_cap_jitter_max_tokens")]
    pub prompt_cache_cap_jitter_max_tokens: i32,

    /// 基础输入达到该门槛后才启用 high-cache token scale，避免短测试请求被放大。
    #[serde(default = "default_prompt_cache_scale_min_input_tokens")]
    pub prompt_cache_scale_min_input_tokens: i32,

    /// 本地 prompt-cache creation 上报频次控制。
    #[serde(default)]
    pub prompt_cache_creation_control: PromptCacheCreationControlConfig,

    /// 本地 prompt-cache 每个会话 scope（conversation_id + 路由命名空间）最多保留的 fingerprint
    /// 条目。scope 不含账号，同一会话换号后仍命中同一组条目；键名里的 PerAccount 只为兼容保留。
    #[serde(default = "default_prompt_cache_max_entries_per_account")]
    pub prompt_cache_max_entries_per_account: usize,

    /// 本地 prompt-cache 全局最多保留的 fingerprint 条目。
    #[serde(default = "default_prompt_cache_max_entries_global")]
    pub prompt_cache_max_entries_global: usize,

    /// 本地 prompt-cache 单条 fingerprint 的最大 TTL 秒数。
    ///
    /// 实际 TTL 会取上游 cache_control TTL 与该值的较小值；默认值不会缩短现有 5m/1h 行为。
    #[serde(default = "default_prompt_cache_entry_ttl_secs")]
    pub prompt_cache_entry_ttl_secs: u64,

    /// 本地 prompt-cache 估算内存上限。
    #[serde(default = "default_prompt_cache_estimated_bytes_limit")]
    pub prompt_cache_estimated_bytes_limit: u64,

    /// 下游 usage 上报整理配置。
    ///
    /// 默认策略先应用，再按路径前缀使用最长匹配覆盖；只影响 response usage
    /// 和后台 usage record，不影响 prompt-cache reader 计算、tracker 更新和上游请求。
    #[serde(default)]
    pub reported_usage: ReportedUsageConfig,

    /// 路径级缓存策略覆盖。
    ///
    /// 旧的全局 prompt-cache/cachePoint/reportedUsage 字段仍作为默认值；这里可以按路径前缀
    /// 覆盖高缓存模拟、写入频次控制、usage 上报和真实 cachePoint 行为。
    #[serde(default)]
    pub cache_policy: CachePolicyConfig,

    /// 路由定义。路由键就是地址前缀，一律以平台开头：`/claude`、`/claude/{name}`、`/gemini`、
    /// `/gemini/{name}`，实际接口为 `/claude/{name}/v1/messages` 等。没有列入这里的路由名返回 404。
    #[serde(default)]
    pub routes: RoutesConfig,

    /// Route scenario most recently applied in full from the admin route scenario page; only
    /// used to show which scenario is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_route_scenario_id: Option<u64>,

    /// 请求级 usage record 内存保留上限。
    #[serde(default = "default_usage_record_limit")]
    pub usage_record_limit: usize,

    /// Admin 高缓存请求阈值。
    #[serde(default = "default_high_cache_threshold")]
    pub high_cache_threshold: i32,

    /// 是否自动清理过期审计日志（含账号异动）。默认关闭：升级后不删除任何已有记录，
    /// 由管理员在审计页确认后手动开启。
    #[serde(default)]
    pub audit_log_retention_enabled: bool,

    /// 审计日志保留天数；开启自动清理后，后台按批删除更早的记录。
    #[serde(default = "default_audit_log_retention_days")]
    pub audit_log_retention_days: u32,

    /// 是否自动清理过期的用量明细（`usage_records`）。默认关闭：升级后不删任何已有记录，
    /// 由管理员在运行配置里确认后开启。汇总表不受影响，总览和趋势继续可用。
    #[serde(default)]
    pub usage_record_retention_enabled: bool,

    /// 用量明细保留天数；开启后，后台按批物理删除更早的明细（含已软删的墓碑行）。
    #[serde(default = "default_usage_record_retention_days")]
    pub usage_record_retention_days: u32,

    /// 外部备用号池和直连/预检 fallback 策略。
    #[serde(default)]
    pub accounts: AccountsConfig,

    /// 配置文件路径（运行时元数据，不写入 JSON）
    #[serde(skip)]
    config_path: Option<PathBuf>,
}

pub(crate) fn default_host() -> String {
    "127.0.0.1".to_string()
}

pub(crate) fn default_port() -> u16 {
    8080
}

pub(crate) const CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION: u32 = 3;

impl Config {}

impl Default for Config {
    fn default() -> Self {
        Self {
            compiled_routes: None,
            runtime_config_migration_version: CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION,
            postgres: PostgresConfig::default(),
            redis: RedisConfig::default(),
            observability_redis: default_observability_redis_config(),
            host: default_host(),
            port: default_port(),
            api_key: None,
            api_keys: Vec::new(),
            tls_backend: default_tls_backend(),
            proxy_url: None,
            proxy_username: None,
            proxy_password: None,
            admin_api_key: None,
            request_admission: RequestAdmissionConfig::default(),
            request_api_key_policies: Vec::new(),
            stream_pre_output_hold_secs: default_stream_pre_output_hold_secs(),
            inference_upstream_max_attempts: default_inference_upstream_max_attempts(),
            prompt_injection: PromptInjectionConfig::default(),
            route_features: RouteFeaturesConfig::default(),
            compat_profile: default_compat_profile(),
            model_mapping: ModelMappingConfig::default(),
            prompt_cache_target_read_ratio: default_prompt_cache_target_read_ratio(),
            prompt_cache_token_scale: default_prompt_cache_token_scale(),
            prompt_cache_max_simulated_input_tokens:
                default_prompt_cache_max_simulated_input_tokens(),
            prompt_cache_cap_jitter_min_tokens: default_prompt_cache_cap_jitter_min_tokens(),
            prompt_cache_cap_jitter_max_tokens: default_prompt_cache_cap_jitter_max_tokens(),
            prompt_cache_scale_min_input_tokens: default_prompt_cache_scale_min_input_tokens(),
            prompt_cache_creation_control: PromptCacheCreationControlConfig::default(),
            prompt_cache_max_entries_per_account: default_prompt_cache_max_entries_per_account(),
            prompt_cache_max_entries_global: default_prompt_cache_max_entries_global(),
            prompt_cache_entry_ttl_secs: default_prompt_cache_entry_ttl_secs(),
            prompt_cache_estimated_bytes_limit: default_prompt_cache_estimated_bytes_limit(),
            reported_usage: ReportedUsageConfig::default(),
            cache_policy: CachePolicyConfig::default(),
            routes: RoutesConfig::default(),
            active_route_scenario_id: None,
            usage_record_limit: default_usage_record_limit(),
            high_cache_threshold: default_high_cache_threshold(),
            audit_log_retention_enabled: false,
            audit_log_retention_days: default_audit_log_retention_days(),
            usage_record_retention_enabled: false,
            usage_record_retention_days: default_usage_record_retention_days(),
            accounts: AccountsConfig::default(),
            config_path: None,
        }
    }
}

impl Config {
    /// 获取默认配置文件路径
    pub fn default_config_path() -> &'static str {
        "config.json"
    }

    pub fn cache_policy_for_path(&self, path: &str) -> ResolvedCacheRoutePolicy {
        self.routes
            .compile_with_config(self)
            .match_endpoint_or_default(path)
            .expect("builtin default route")
            .cache_policy
            .clone()
    }

    /// 返回规范化后的客户端调用 API Key 列表。
    ///
    /// 历史配置只包含 `apiKey`；新配置可以额外包含 `apiKeys`。这里统一去空、trim、去重，
    /// 并保留原始顺序，保证旧主 key 仍排在第一位。
    pub fn request_api_keys(&self) -> Vec<String> {
        let mut keys = normalize_request_api_keys(
            self.api_key
                .iter()
                .chain(self.api_keys.iter())
                .map(String::as_str),
        );
        for policy in &self.request_api_key_policies {
            keys.extend(normalize_request_api_keys([policy.api_key.as_str()]));
        }
        normalize_request_api_keys(keys)
    }

    /// Returns normalized managed policies with duplicate secrets collapsed.
    ///
    /// The first entry wins so an operator cannot accidentally change a
    /// client's limits by adding a duplicate later in the file.
    pub fn request_api_key_policies(&self) -> Vec<RequestApiKeyPolicy> {
        let mut seen = BTreeSet::new();
        self.request_api_key_policies
            .iter()
            .filter_map(|policy| policy.clone().normalized())
            .filter(|policy| seen.insert(policy.api_key.clone()))
            .collect()
    }

    pub fn set_request_api_key_policies(
        &mut self,
        policies: impl IntoIterator<Item = RequestApiKeyPolicy>,
    ) {
        let mut seen = BTreeSet::new();
        self.request_api_key_policies = policies
            .into_iter()
            .filter_map(RequestApiKeyPolicy::normalized)
            .filter(|policy| seen.insert(policy.api_key.clone()))
            .collect();
    }

    /// Validate that observability Redis cannot share the scheduler Redis fault domain.
    ///
    /// Redis logical databases and key prefixes still execute on the same single-threaded
    /// server. Treating `redis.url` and `observabilityRedis.url` as different merely because
    /// their paths or prefixes differ would therefore preserve the scheduler/usage race this
    /// setting is intended to prevent.
    pub fn validate_redis_fault_domains(&self) -> Result<(), String> {
        let Some(observability_url) = self.observability_redis.configured_url() else {
            return Ok(());
        };
        let Some(business_url) = self.redis.configured_url() else {
            return Err(
                "observabilityRedis.url requires redis.url so the two Redis fault domains can be validated"
                    .to_string(),
            );
        };
        let business = redis_authority_key(business_url)?;
        let observability = redis_authority_key(observability_url)?;
        if business == observability {
            return Err(
                "redis.url and observabilityRedis.url must use distinct Redis authorities; changing DB or keyPrefix is not sufficient"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// 按兼容格式写回客户端调用 API Key。
    ///
    /// 第一个 key 写入历史字段 `apiKey`，其余写入 `apiKeys`，这样旧版本/旧脚本仍能读取主 key。
    pub fn set_request_api_keys(&mut self, keys: impl IntoIterator<Item = impl AsRef<str>>) {
        let mut keys =
            normalize_request_api_keys(keys.into_iter().map(|key| key.as_ref().to_string()));
        self.api_key = keys.first().cloned();
        if !keys.is_empty() {
            keys.remove(0);
        }
        self.api_keys = keys;
    }

    /// 如果数据库 runtime config 缺少客户端调用 Key，则从文件配置补齐一次。
    pub fn fill_missing_access_keys_from(&mut self, file_config: &Config) -> bool {
        let mut changed = false;
        let missing_request_keys = self.request_api_keys().is_empty();
        if missing_request_keys {
            let file_keys = file_config.request_api_keys();
            if !file_keys.is_empty() {
                self.set_request_api_keys(file_keys);
                changed = true;
            }
        }
        if missing_request_keys
            && self.request_api_key_policies.is_empty()
            && !file_config.request_api_key_policies.is_empty()
        {
            self.set_request_api_key_policies(file_config.request_api_key_policies.clone());
            changed = true;
        }
        if self
            .admin_api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .is_none()
        {
            if let Some(admin_key) = file_config
                .admin_api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
            {
                self.admin_api_key = Some(admin_key.to_string());
                changed = true;
            }
        }
        changed
    }

    /// Apply one-way runtime config migrations that keep old PgSQL configs aligned
    /// with current built-in route semantics.
    pub fn apply_runtime_config_migrations(&mut self) -> bool {
        // 更早的配置形态转成路由时会生成没有 id 的路由，回写前先补齐，落库后不再变化。
        self.routes = self.routes.clone().assign_route_ids();
        let mut changed =
            self.runtime_config_migration_version != CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION;
        // v3: `no_cache` 从「不整形」改成「真无缓存」，旧配置里的 no_cache 路由迁到
        // `passthrough`，行为保持不变；要真无缓存的路由由使用者显式改选。
        if self.runtime_config_migration_version < 3 {
            for route in self.routes.routes.iter_mut() {
                if route.cache_policy.cache_type
                    == Some(crate::config::PromptCacheStrategyType::NoCache)
                {
                    route.cache_policy.cache_type =
                        Some(crate::config::PromptCacheStrategyType::Passthrough);
                    changed = true;
                }
            }
        }
        self.runtime_config_migration_version = CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION;
        changed
    }

    pub fn from_json_value(mut value: serde_json::Value) -> anyhow::Result<Self> {
        routes::migrate_path_overrides_to_routes(&mut value);
        Ok(serde_json::from_value(value)?)
    }
    pub fn from_json_str(json: &str) -> anyhow::Result<Self> {
        Self::from_json_value(serde_json::from_str(json)?)
    }

    /// 从文件加载配置
    pub fn load<P: AsRef<Path>>(path: P) -> anyhow::Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            // 配置文件不存在时仍应用部署环境变量；否则纯环境部署无法启用独立存储故障域。
            let mut config = Self::default();
            config.apply_env_overrides();
            config
                .validate_redis_fault_domains()
                .map_err(anyhow::Error::msg)?;
            config.config_path = Some(path.to_path_buf());
            return Ok(config);
        }

        let content = fs::read_to_string(path)?;
        let mut value: serde_json::Value = serde_json::from_str(&content)?;
        routes::migrate_path_overrides_to_routes(&mut value);
        let mut config: Config = serde_json::from_value(value)?;
        config
            .routes
            .validate_with_config(&config)
            .map_err(anyhow::Error::msg)?;
        config.runtime_config_migration_version = CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION;
        config.apply_env_overrides();
        config
            .validate_redis_fault_domains()
            .map_err(anyhow::Error::msg)?;
        config.config_path = Some(path.to_path_buf());
        Ok(config)
    }

    /// Reapply process-owned storage endpoints after loading the persisted runtime config.
    ///
    /// Runtime configuration lives in PostgreSQL, while deployment URLs remain process
    /// authority. Applying these overrides again prevents a stale persisted URL from selecting
    /// the wrong observability fault domain on restart.
    pub(crate) fn apply_storage_env_overrides(&mut self) {
        self.apply_env_overrides();
    }

    pub(crate) fn apply_env_overrides(&mut self) {
        if let Ok(url) = std::env::var("CLAUDE_POOL_POSTGRES_URL") {
            if !url.trim().is_empty() {
                self.postgres.url = Some(url);
            }
        }
        if let Some(parsed) = std::env::var("CLAUDE_POOL_POSTGRES_MAX_CONNECTIONS")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
        {
            self.postgres.max_connections = parsed.max(1);
        }
        if let Some(parsed) = std::env::var("CLAUDE_POOL_POSTGRES_USAGE_MAX_CONNECTIONS")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
        {
            self.postgres.usage_max_connections = parsed.max(1);
        }
        if let Ok(value) = std::env::var("CLAUDE_POOL_POSTGRES_MIGRATE_ON_START") {
            if let Some(parsed) = parse_env_bool(&value) {
                self.postgres.migrate_on_start = parsed;
            }
        }
        if let Ok(value) = std::env::var("CLAUDE_POOL_POSTGRES_COMPRESS_USAGE_ROLLUPS_ON_START") {
            if let Some(parsed) = parse_env_bool(&value) {
                self.postgres.compress_usage_rollups_on_start = parsed;
            }
        }
        if let Ok(url) = std::env::var("CLAUDE_POOL_REDIS_URL") {
            if !url.trim().is_empty() {
                self.redis.url = Some(url);
            }
        }
        if let Ok(url) = std::env::var("CLAUDE_POOL_OBSERVABILITY_REDIS_URL") {
            if !url.trim().is_empty() {
                self.observability_redis.url = Some(url);
            }
        }
        if let Ok(prefix) = std::env::var("CLAUDE_POOL_OBSERVABILITY_REDIS_KEY_PREFIX") {
            if !prefix.trim().is_empty() {
                self.observability_redis.key_prefix = prefix;
            }
        }
    }

    /// 设置运行时配置路径元数据。数据库加载的配置没有对应文件路径。
    pub(crate) fn set_config_path_for_runtime(&mut self, path: Option<PathBuf>) {
        self.config_path = path;
    }
}

pub(crate) fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[derive(Default)]
    struct TestEndpointRule {
        mode: super::RouteRuleMode,
        rules: Vec<String>,
    }
    impl TestEndpointRule {
        fn allows(&self, endpoint: &str) -> bool {
            super::route_policy_allows(self.mode, &self.rules, endpoint)
        }
    }

    use super::*;

    #[test]
    fn observability_redis_is_optional_and_uses_its_own_prefix() {
        let config: Config = Config::from_json_str("{}").unwrap();
        assert!(config.observability_redis.url.is_none());
        assert_eq!(
            config.observability_redis.key_prefix,
            "claude_pool:observability"
        );
        assert!(config.validate_redis_fault_domains().is_ok());
    }

    #[test]
    fn observability_redis_rejects_the_business_authority_even_with_another_db_or_prefix() {
        for observability_url in [
            "redis://cache.internal:6379/0",
            "redis://cache.internal:6379/15",
            "rediss://CACHE.INTERNAL:6379/7",
        ] {
            let mut config = Config::default();
            config.redis.url = Some("redis://cache.internal:6379/0".to_string());
            config.redis.key_prefix = "business".to_string();
            config.observability_redis.url = Some(observability_url.to_string());
            config.observability_redis.key_prefix = "observability".to_string();

            let error = config.validate_redis_fault_domains().unwrap_err();
            assert!(error.contains("distinct Redis authorities"), "{error}");
        }

        for observability_url in ["redis://localhost:6379/15", "redis://[::1]:6379/15"] {
            let mut config = Config::default();
            config.redis.url = Some("redis://127.0.0.1:6379/0".to_string());
            config.observability_redis.url = Some(observability_url.to_string());
            assert!(
                config
                    .validate_redis_fault_domains()
                    .unwrap_err()
                    .contains("distinct Redis authorities")
            );
        }
    }

    #[test]
    fn observability_redis_accepts_a_distinct_network_authority() {
        for observability_url in [
            "redis://cache.internal:6380/0",
            "redis://metrics.internal:6379/0",
        ] {
            let mut config = Config::default();
            config.redis.url = Some("redis://cache.internal:6379/0".to_string());
            config.observability_redis.url = Some(observability_url.to_string());
            assert!(
                config.validate_redis_fault_domains().is_ok(),
                "{observability_url} should be a distinct authority"
            );
        }
    }

    #[test]
    fn observability_redis_requires_a_valid_business_authority() {
        let mut missing_business = Config::default();
        missing_business.observability_redis.url =
            Some("redis://metrics.internal:6379/0".to_string());
        assert!(
            missing_business
                .validate_redis_fault_domains()
                .unwrap_err()
                .contains("requires redis.url")
        );

        let mut invalid_observability = Config::default();
        invalid_observability.redis.url = Some("redis://cache.internal:6379/0".to_string());
        invalid_observability.observability_redis.url = Some("not a URL".to_string());
        assert!(
            invalid_observability
                .validate_redis_fault_domains()
                .unwrap_err()
                .contains("absolute")
        );
    }

    #[test]
    fn default_compat_profile_is_claude_code() {
        assert_eq!(Config::default().compat_profile, CompatProfile::ClaudeCode);
    }

    #[test]
    fn cache_hit_shaping_round_trips_and_resolves_per_strategy() {
        let json = r#"{
            "pathOverrides": {
                "/dfcache/minea": {
                    "cacheType": "current_high_cache",
                    "hitShaping": { "targetHitRatio": 0.85, "minCacheCreationTokens": 2048 }
                },
                "/dfcache/pool": { "cacheType": "prefix_tool" },
                "/na": { "cacheType": "no_cache" }
            }
        }"#;
        let config = Config::from_json_value(serde_json::json!({"cachePolicy": serde_json::from_str::<serde_json::Value>(json).unwrap()})).unwrap();
        let cache_policy = config.cache_policy.clone();
        let round_trip: CachePolicyConfig =
            serde_json::from_str(&serde_json::to_string(&cache_policy).unwrap()).unwrap();
        assert_eq!(round_trip, cache_policy);

        let minea = config
            .cache_policy_for_path("/claude/minea/v1/messages")
            .policy
            .hit_shaping;
        // 没有显式开启时保持关闭。
        assert!(!minea.enabled);
        assert_eq!(minea.target_hit_ratio, 0.85);
        assert_eq!(minea.min_cache_creation_tokens, 2048);
        assert_eq!(minea.min_cache_read_tokens, 1024);

        // 默认关闭，没有单独配置的策略继承默认值。
        assert!(!CacheHitShapingPolicy::default().enabled);
        let pool = config
            .cache_policy_for_path("/claude/pool/v1/messages")
            .policy
            .hit_shaping;
        assert_eq!(pool, CacheHitShapingPolicy::default());
        let v1 = config
            .cache_policy_for_path("/claude/v1/messages")
            .policy
            .hit_shaping;
        assert_eq!(v1, CacheHitShapingPolicy::default());

        // no_cache 不整形。
        let na = config
            .cache_policy_for_path("/claude/na/v1/messages")
            .policy
            .hit_shaping;
        assert!(!na.enabled);
    }

    #[test]
    fn cold_request_guard_defaults_off_and_resolves_per_route() {
        let mut config = Config::default();
        assert!(
            !config
                .cache_policy_for_path("/claude/minea/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        let patch: CacheRoutePolicyPatch = serde_json::from_value(serde_json::json!({
            "cacheType": "current_high_cache",
            "coldRequestGuard": {"enabled": true}
        }))
        .expect("patch json");
        assert_eq!(
            patch.cold_request_guard,
            Some(ColdRequestGuardPolicyPatch {
                enabled: Some(true)
            })
        );
        assert!(!patch.is_empty());
        config
            .routes
            .route_mut(&"/claude/minea".to_string())
            .cache_policy = patch.clone();
        assert!(
            config
                .cache_policy_for_path("/claude/minea/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        // 其他路由不受影响；no_cache 路由始终关闭。
        assert!(
            !config
                .cache_policy_for_path("/claude/mineb/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        config
            .routes
            .route_mut(&"/claude/na".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::NoCache),
            ..patch
        };
        assert!(
            !config
                .cache_policy_for_path("/claude/na/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        // 序列化往返：未配置时不输出多余字段以外的变化。
        let empty = CacheRoutePolicyPatch::default();
        assert!(empty.is_empty());
        let round_trip: CacheRoutePolicyPatch = serde_json::from_value(
            serde_json::to_value(&config.routes.route_mut("/claude/minea").cache_policy).unwrap(),
        )
        .unwrap();
        assert_eq!(
            round_trip.cold_request_guard,
            Some(ColdRequestGuardPolicyPatch {
                enabled: Some(true)
            })
        );
    }

    #[test]
    fn zero_usage_repair_defaults_on_and_layers_template_and_route_overrides() {
        let mut config = Config::default();
        let defaults = config
            .cache_policy_for_path("/claude/minea/v1/messages")
            .policy
            .zero_usage_repair;
        assert!(defaults.input.enabled && defaults.output.enabled);
        assert_eq!(defaults.output.fallback, ZeroUsageFallback::Keep);
        assert_eq!(defaults.output.ratio_percent, 0.5);

        // 模板改输出兜底为按比例，路由再单独关掉输入估算。
        config.cache_policy.current_high_cache = serde_json::from_value(serde_json::json!({
            "zeroUsageRepair": {"output": {"fallback": "ratio", "ratioPercent": 1.5, "maxTokens": 80}}
        }))
        .expect("template patch");
        let route_patch: CacheRoutePolicyPatch = serde_json::from_value(serde_json::json!({
            "cacheType": "current_high_cache",
            "zeroUsageRepair": {"input": {"enabled": false}}
        }))
        .expect("route patch");
        assert!(!route_patch.is_empty());
        config.routes.route_mut("/claude/minea").cache_policy = route_patch.clone();
        let resolved = config
            .cache_policy_for_path("/claude/minea/v1/messages")
            .policy
            .zero_usage_repair;
        assert!(!resolved.input.enabled);
        assert!(resolved.output.enabled);
        assert_eq!(resolved.output.fallback, ZeroUsageFallback::Ratio);
        assert_eq!(resolved.output.ratio_percent, 1.5);
        assert_eq!(resolved.output.max_tokens, 80);

        // 无缓存路由同样生效（零用量修复与缓存策略无关）。
        config.routes.route_mut("/claude/na").cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::NoCache),
            ..route_patch.clone()
        };
        let no_cache = config
            .cache_policy_for_path("/claude/na/v1/messages")
            .policy
            .zero_usage_repair;
        assert!(!no_cache.input.enabled);
        assert!(no_cache.output.enabled);

        let round_trip: CacheRoutePolicyPatch =
            serde_json::from_value(serde_json::to_value(&route_patch).unwrap()).unwrap();
        assert_eq!(round_trip.zero_usage_repair, route_patch.zero_usage_repair);
    }

    #[test]
    fn zero_usage_repair_rejects_invalid_route_values() {
        let patch: CacheRoutePolicyPatch = serde_json::from_value(serde_json::json!({
            "cacheType": "no_cache",
            "zeroUsageRepair": {"output": {"fallback": "range", "minTokens": 30, "maxTokens": 10}}
        }))
        .expect("patch json");
        let base = Config::default()
            .cache_policy_for_path("/claude/cc/v1/messages")
            .policy;
        let err = patch.validate("routes./cc.cachePolicy", base).unwrap_err();
        assert!(err.contains("zeroUsageRepair.output.maxTokens"), "{err}");
    }

    #[test]
    fn cache_hit_shaping_rejects_out_of_range_values() {
        let patch = CacheRoutePolicyPatch {
            hit_shaping: Some(CacheHitShapingPolicyPatch {
                target_hit_ratio: Some(1.2),
                ..CacheHitShapingPolicyPatch::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        let base = Config::default().legacy_cache_route_policy_default();
        assert!(patch.validate("test", base.clone()).is_err());
        let patch = CacheRoutePolicyPatch {
            hit_shaping: Some(CacheHitShapingPolicyPatch {
                min_cache_read_tokens: Some(-1),
                ..CacheHitShapingPolicyPatch::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        assert!(patch.validate("test", base).is_err());
    }

    #[test]
    fn default_prompt_cache_target_read_ratio_is_98_percent() {
        assert_eq!(Config::default().prompt_cache_target_read_ratio, 0.98);
    }

    #[test]
    fn parse_env_bool_accepts_common_values() {
        assert_eq!(parse_env_bool("true"), Some(true));
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool("YES"), Some(true));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("maybe"), None);
    }

    #[test]
    fn default_prompt_cache_token_amplification_is_configured() {
        let config = Config::default();

        assert_eq!(config.prompt_cache_token_scale, 1.6);
        assert_eq!(config.prompt_cache_max_simulated_input_tokens, 300_000);
        assert_eq!(config.prompt_cache_cap_jitter_min_tokens, 12_000);
        assert_eq!(config.prompt_cache_cap_jitter_max_tokens, 24_000);
        assert_eq!(config.prompt_cache_scale_min_input_tokens, 20_000);
    }

    #[test]
    fn request_api_keys_support_legacy_single_key() {
        let config: Config = Config::from_json_str(r#"{"apiKey":" sk-legacy "}"#).unwrap();

        assert_eq!(config.request_api_keys(), vec!["sk-legacy".to_string()]);
    }

    #[test]
    fn managed_request_key_policies_are_additive_and_keep_legacy_keys() {
        let config: Config = Config::from_json_str(
            r#"{
                "apiKey": "sk-legacy-primary",
                "apiKeys": ["sk-legacy-extra"],
                "requestAdmission": {
                    "rpm": 300,
                    "maxConcurrentRequests": 32,
                    "maxQueuedRequests": 64,
                    "queueTimeoutMs": 1000
                },
                "requestApiKeyPolicies": [{
                    "apiKey": "sk-managed",
                    "name": "client-a",
                    "enabled": true,
                    "requestAdmission": {
                        "rpm": 120,
                        "maxConcurrentRequests": 5,
                        "maxQueuedRequests": 7,
                        "queueTimeoutMs": 2500
                    }
                }]
            }"#,
        )
        .unwrap();

        assert_eq!(
            config.request_api_keys(),
            vec![
                "sk-legacy-primary".to_string(),
                "sk-legacy-extra".to_string(),
                "sk-managed".to_string(),
            ]
        );
        assert_eq!(config.request_admission, RequestAdmissionConfig::default());
        assert_eq!(config.request_api_key_policies().len(), 1);
        assert_eq!(
            config.request_api_key_policies()[0].request_admission,
            Some(RequestAdmissionConfig {
                rpm: 120,
                max_concurrent_requests: 5,
                max_queued_requests: 7,
                queue_timeout_ms: 2_500,
            })
        );

        let round_trip: Config =
            Config::from_json_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(round_trip.request_api_keys(), config.request_api_keys());
        assert_eq!(
            round_trip.request_api_key_policies(),
            config.request_api_key_policies()
        );
    }

    #[test]
    fn request_admission_has_conservative_defaults_and_explicit_zero_disables() {
        let fresh = Config::default();
        assert_eq!(fresh.request_admission, RequestAdmissionConfig::default());
        assert_eq!(fresh.request_admission.rpm, 300);
        assert_eq!(fresh.request_admission.max_concurrent_requests, 32);
        assert_eq!(fresh.request_admission.max_queued_requests, 64);
        assert_eq!(fresh.request_admission.queue_timeout_ms, 1_000);
        let serialized = serde_json::to_value(&fresh).unwrap();
        assert_eq!(serialized["requestAdmission"]["rpm"], 300);
        assert_eq!(
            serde_json::from_value::<Config>(serialized)
                .unwrap()
                .request_admission,
            fresh.request_admission
        );

        let legacy: Config = Config::from_json_str(r#"{"apiKey":"sk-legacy"}"#).unwrap();
        assert_eq!(legacy.request_admission, RequestAdmissionConfig::default());

        let legacy_null: Config =
            Config::from_json_str(r#"{"apiKey":"sk-legacy","requestAdmission":null}"#).unwrap();
        assert_eq!(
            legacy_null.request_admission,
            RequestAdmissionConfig::default()
        );

        let partial: Config = Config::from_json_str(
            r#"{
                "apiKey":"sk-test",
                "requestAdmission": { "rpm": 0 }
            }"#,
        )
        .unwrap();
        assert_eq!(partial.request_admission.rpm, 0);
        assert_eq!(partial.request_admission.max_concurrent_requests, 32);
        assert_eq!(partial.request_admission.max_queued_requests, 64);
        assert_eq!(partial.request_admission.queue_timeout_ms, 1_000);
        assert!(partial.request_admission.normalized().enabled());

        let queue_only: Config = Config::from_json_str(
            r#"{
                "requestAdmission": {
                    "rpm": 0,
                    "maxConcurrentRequests": 0,
                    "maxQueuedRequests": 64,
                    "queueTimeoutMs": 1000
                }
            }"#,
        )
        .unwrap();
        assert!(!queue_only.request_admission.enabled());
        assert_eq!(
            queue_only.request_admission.normalized(),
            RequestAdmissionConfig::disabled()
        );

        let partial_queue_disabled: Config = Config::from_json_str(
            r#"{
                "requestAdmission": {
                    "rpm": 300,
                    "maxConcurrentRequests": 32,
                    "maxQueuedRequests": 0
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            partial_queue_disabled.request_admission.queue_timeout_ms,
            1_000
        );
        assert_eq!(
            partial_queue_disabled
                .request_admission
                .normalized()
                .queue_timeout_ms,
            0
        );

        let disabled: Config = Config::from_json_str(
            r#"{
                "apiKey":"sk-test",
                "requestAdmission": {
                    "rpm": 0,
                    "maxConcurrentRequests": 0,
                    "maxQueuedRequests": 0,
                    "queueTimeoutMs": 0
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            disabled.request_admission,
            RequestAdmissionConfig::disabled()
        );
        assert!(!disabled.request_admission.enabled());
        assert_eq!(
            disabled.request_admission.normalized(),
            disabled.request_admission
        );
    }

    #[test]
    fn request_admission_rejects_admin_values_above_hard_bounds() {
        let config = RequestAdmissionConfig {
            rpm: MAX_REQUEST_API_KEY_RPM + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());
        assert_eq!(config.normalized().rpm, MAX_REQUEST_API_KEY_RPM);

        let config = RequestAdmissionConfig {
            max_concurrent_requests: MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        let config = RequestAdmissionConfig {
            max_queued_requests: MAX_REQUEST_API_KEY_QUEUED_REQUESTS + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        let config = RequestAdmissionConfig {
            queue_timeout_ms: MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn request_api_keys_merge_and_deduplicate_primary_and_extra_keys() {
        let config: Config = Config::from_json_str(
            r#"{
                "apiKey": "sk-primary",
                "apiKeys": ["sk-extra", "sk-primary", "", " sk-third "]
            }"#,
        )
        .unwrap();

        assert_eq!(
            config.request_api_keys(),
            vec![
                "sk-primary".to_string(),
                "sk-extra".to_string(),
                "sk-third".to_string()
            ]
        );
    }

    #[test]
    fn set_request_api_keys_preserves_legacy_primary_field() {
        let mut config = Config::default();
        config.set_request_api_keys([" sk-a ", "sk-b", "sk-a"]);

        assert_eq!(config.api_key.as_deref(), Some("sk-a"));
        assert_eq!(config.api_keys, vec!["sk-b".to_string()]);
    }

    #[test]
    fn fill_missing_access_keys_from_file_does_not_override_existing_database_keys() {
        let mut database = Config::default();
        database.set_request_api_keys(["sk-db"]);
        database.admin_api_key = Some("sk-admin-db".to_string());
        let mut file = Config::default();
        file.set_request_api_keys(["sk-file"]);
        file.admin_api_key = Some("sk-admin-file".to_string());

        assert!(!database.fill_missing_access_keys_from(&file));
        assert_eq!(database.request_api_keys(), vec!["sk-db".to_string()]);
        assert_eq!(database.admin_api_key.as_deref(), Some("sk-admin-db"));
    }

    #[test]
    fn fill_missing_access_keys_from_file_initializes_historical_database_config() {
        let mut database = Config::default();
        let mut file = Config::default();
        file.set_request_api_keys(["sk-file", "sk-extra"]);
        file.set_request_api_key_policies([RequestApiKeyPolicy {
            allowed_routes: Vec::new(),
            usage_limits: Vec::new(),
            api_key: "sk-extra".to_string(),
            name: "file-managed".to_string(),
            enabled: true,
            request_admission: Some(RequestAdmissionConfig {
                max_concurrent_requests: 4,
                ..RequestAdmissionConfig::default()
            }),
        }]);
        file.admin_api_key = Some("sk-admin-file".to_string());

        assert!(database.fill_missing_access_keys_from(&file));
        assert_eq!(
            database.request_api_keys(),
            vec!["sk-file".to_string(), "sk-extra".to_string()]
        );
        assert_eq!(
            database.request_api_key_policies(),
            file.request_api_key_policies()
        );
        assert_eq!(database.admin_api_key.as_deref(), Some("sk-admin-file"));
    }

    #[test]
    fn fill_missing_access_keys_does_not_resurrect_removed_managed_key_from_file() {
        let mut database = Config::default();
        database.set_request_api_keys(["sk-legacy"]);
        let mut file = Config::default();
        file.set_request_api_keys(["sk-legacy", "sk-removed"]);
        file.set_request_api_key_policies([RequestApiKeyPolicy {
            allowed_routes: Vec::new(),
            usage_limits: Vec::new(),
            api_key: "sk-removed".to_string(),
            name: "stale-file-entry".to_string(),
            enabled: true,
            request_admission: Some(RequestAdmissionConfig::default()),
        }]);

        assert!(!database.fill_missing_access_keys_from(&file));
        assert_eq!(
            database.request_api_keys(),
            vec!["sk-legacy".to_string()],
            "database key removal must not be undone by stale file policies"
        );
        assert!(database.request_api_key_policies().is_empty());
    }

    #[test]
    fn account_capacity_wait_is_always_bounded() {
        let mut config = AccountsConfig::default();
        assert_eq!(config.effective_dispatch_max_wait_secs(), 60);

        config.dispatch_max_wait_secs = 0;
        assert_eq!(config.effective_dispatch_max_wait_secs(), 60);

        config.dispatch_max_wait_secs = 7;
        assert_eq!(config.effective_dispatch_max_wait_secs(), 7);
    }

    #[test]
    fn account_route_policy_denies_matching_routes_only() {
        let mut config = TestEndpointRule {
            mode: RouteRuleMode::DenyList,
            rules: vec!["/claude/cc".to_string(), "/claude/team-a".to_string()],
            ..TestEndpointRule::default()
        };

        assert!(!config.allows("/claude/cc/v1/messages"));
        assert!(!config.allows("/claude/team-a/v1/messages"));
        assert!(config.allows("/claude/v1/messages"));

        config.rules = vec!["*".to_string()];
        assert!(!config.allows("/claude/v1/messages"));
        assert!(!config.allows("/claude/ha/v1/messages"));
    }

    #[test]
    fn account_route_policy_allow_list_requires_a_match() {
        let config = TestEndpointRule {
            mode: RouteRuleMode::AllowList,
            rules: vec!["/claude/ha".to_string(), "/claude/team-b".to_string()],
            ..TestEndpointRule::default()
        };

        assert!(config.allows("/claude/ha/v1/messages"));
        assert!(config.allows("/claude/team-b/v1/messages"));
        assert!(!config.allows("/claude/cc/v1/messages"));
        assert!(!config.allows("/claude/v1/messages"));
    }

    #[test]
    fn account_route_policy_matches_case_insensitively() {
        let config = TestEndpointRule {
            mode: RouteRuleMode::AllowList,
            rules: vec!["/Claude/CC/".to_string()],
            ..TestEndpointRule::default()
        };

        assert!(config.allows("/claude/cc/v1/messages"));
        assert!(config.allows("/CLAUDE/cc/v1/messages"));
        assert!(!config.allows("/claude/ha/v1/messages"));
    }

    /// 规则写的是路由键，与请求所在的路由完全一致才匹配：默认路由 /claude 的规则不连带匹配 /claude/cc，
    /// 带着接口路径的规则（/claude/cc/v1）、不带平台的旧规则（/cc、/v1）什么都不匹配。
    #[test]
    fn account_route_policy_matches_the_exact_route_key() {
        let mut config = TestEndpointRule {
            mode: RouteRuleMode::AllowList,
            rules: vec!["/claude".to_string()],
            ..TestEndpointRule::default()
        };

        assert!(config.allows("/claude/v1/messages"));
        assert!(config.allows("/claude/v1/messages/count_tokens"));
        assert!(!config.allows("/claude/cc/v1/messages"));
        assert!(!config.allows("/claude/ha/v1/messages"));
        assert!(!config.allows("/gemini/v1beta/models/x:generateContent"));

        config.rules = vec!["/gemini".to_string()];
        assert!(config.allows("/gemini/v1beta/models/x:generateContent"));
        assert!(config.allows("/gemini/v1/models/x:generateContent"));
        assert!(!config.allows("/gemini/cc/v1beta/models/x:generateContent"));

        config.rules = vec![
            "/claude/cc/v1".to_string(),
            "/cc".to_string(),
            "/v1".to_string(),
        ];
        assert!(!config.allows("/claude/cc/v1/messages"));
        assert!(!config.allows("/claude/v1/messages"));
    }

    #[test]
    fn account_stream_response_mode_accepts_legacy_capture_value() {
        let config: Config = Config::from_json_str(
            r#"{
                "apiKey": "sk-test",
                "accounts": {
                    "streamResponseMode": "event_passthrough_capture"
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            config.accounts.stream_response_mode,
            StreamResponseMode::EventPassthrough
        );
    }

    #[test]
    fn reported_usage_deserializes_from_camel_case_config() {
        let config: Config = Config::from_json_str(
            r#"{
                "apiKey": "sk-test",
                "reportedUsage": {
                    "default": {
                        "finalCacheReadMaxTokens": 800000,
                        "finalCacheCreationMaxTokens": 500000,
                        "input": { "mode": "raw" }
                    },
	                    "pathOverrides": {
	                        "cc": {
	                            "finalCacheReadMaxTokens": 300000,
	                            "finalCacheReadJitterMinTokens": 8000,
	                            "finalCacheReadJitterMaxTokens": 24000,
	                            "finalCacheCreationMaxTokens": 180000,
	                            "finalCacheCreationJitterMinTokens": 9000,
	                            "finalCacheCreationJitterMaxTokens": 21000,
	                            "finalOutputGuardEnabled": false,
	                            "outputUpliftMinTokens": 1000,
	                            "outputUpliftPercent": 50,
	                            "finalOutputMaxTokens": 200000,
	                            "finalOutputJitterMinTokens": 5000,
	                            "finalOutputJitterMaxTokens": 12000,
	                            "input": {
	                                "mode": "sample-max",
	                                "maxTokens": 64,
	                                "moveDeltaToCacheRead": true
                            },
                            "cacheCreation": {
                                "mode": "sample-target",
                                "targetTokens": 2048
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            config
                .reported_usage
                .policy_for_path("/claude/v1/messages")
                .input
                .mode,
            ReportedUsageFieldMode::Raw
        );
        assert_eq!(
            config
                .reported_usage
                .policy_for_path("/claude/v1/messages")
                .final_cache_read_max_tokens,
            800_000
        );
        assert_eq!(
            config
                .reported_usage
                .policy_for_path("/claude/v1/messages")
                .final_cache_creation_max_tokens,
            500_000
        );
        let policy = config
            .routes
            .match_endpoint("/claude/cc/v1/messages")
            .unwrap()
            .reported_usage
            .clone()
            .unwrap();
        assert_eq!(policy.final_cache_read_max_tokens, 300_000);
        assert_eq!(policy.final_cache_read_jitter_min_tokens, 8_000);
        assert_eq!(policy.final_cache_read_jitter_max_tokens, 24_000);
        assert_eq!(policy.final_cache_creation_max_tokens, 180_000);
        assert_eq!(policy.final_cache_creation_jitter_min_tokens, 9_000);
        assert_eq!(policy.final_cache_creation_jitter_max_tokens, 21_000);
        assert!(!policy.final_output_guard_enabled);
        assert_eq!(policy.output_uplift_min_tokens, 1_000);
        assert_eq!(policy.output_uplift_percent, 50);
        assert_eq!(policy.final_output_max_tokens, 200_000);
        assert_eq!(policy.final_output_jitter_min_tokens, 5_000);
        assert_eq!(policy.final_output_jitter_max_tokens, 12_000);
        assert_eq!(policy.input.mode, ReportedUsageFieldMode::SampleMax);
        assert_eq!(policy.input.max_tokens, 64);
        assert!(policy.input.move_delta_to_cache_read);
        assert_eq!(
            policy.cache_creation.mode,
            ReportedUsageFieldMode::SampleTarget
        );
        assert_eq!(policy.cache_creation.target_tokens, 2048);
    }

    #[test]
    fn prompt_cache_token_amplification_deserializes_from_camel_case_config() {
        let config: Config = Config::from_json_str(
            r#"{
                "apiKey": "sk-test",
                "promptCacheTokenScale": 1.5,
                "promptCacheMaxSimulatedInputTokens": 200000,
                "promptCacheCapJitterMinTokens": 5000,
                "promptCacheCapJitterMaxTokens": 20000,
                "promptCacheScaleMinInputTokens": 10000
            }"#,
        )
        .unwrap();

        assert_eq!(config.prompt_cache_token_scale, 1.5);
        assert_eq!(config.prompt_cache_max_simulated_input_tokens, 200_000);
        assert_eq!(config.prompt_cache_cap_jitter_min_tokens, 5_000);
        assert_eq!(config.prompt_cache_cap_jitter_max_tokens, 20_000);
        assert_eq!(config.prompt_cache_scale_min_input_tokens, 10_000);
    }

    #[test]
    fn payload_shaping_patch_preserves_unspecified_fields() {
        let base = PayloadShapingConfig {
            enabled: true,
            truncate_historical_tool_results: true,
            historical_tool_result_max_chars: 12_345,
            historical_tool_result_head_lines: 12,
            historical_tool_result_tail_lines: 6,
            discard_historical_thinking: true,
            compress_tool_definitions: true,
            tool_definitions_budget_bytes: 44_000,
            tool_description_max_chars: 3_333,
            tool_schema_annotation_max_chars: 444,
            web_fetch_trim_enabled: true,
            web_fetch_body_max_chars: 8_888,
            fit_current_payload_to_budget: false,
            truncate_current_tool_results: false,
            current_tool_result_max_chars: 77_000,
            truncate_current_user_content: false,
            current_user_content_max_chars: 88_000,
            truncate_current_documents: false,
            current_document_max_chars: 99_000,
            truncate_current_images: false,
            current_images_max_bytes: 111_000,
            oversized_image_handling: OversizedImageHandling::DropWithPlaceholder,
        };

        let patch: PayloadShapingConfigPatch = serde_json::from_value(serde_json::json!({
            "fitCurrentPayloadToBudget": true,
            "currentUserContentMaxChars": 4096,
            "compressToolDefinitions": false
        }))
        .expect("patch");
        let merged = patch.apply_to(base);

        assert!(merged.fit_current_payload_to_budget);
        assert_eq!(merged.current_user_content_max_chars, 4_096);
        assert!(!merged.compress_tool_definitions);
        assert_eq!(merged.historical_tool_result_max_chars, 12_345);
        assert_eq!(merged.tool_definitions_budget_bytes, 44_000);
        assert_eq!(merged.current_images_max_bytes, 111_000);
        assert_eq!(
            merged.oversized_image_handling,
            OversizedImageHandling::DropWithPlaceholder
        );
    }

    #[test]
    fn reported_usage_default_and_prefix_overrides_match_longest_prefix() {
        let mut config = Config::default();
        config.routes.route_mut("/claude/cc/v1").reported_usage = Some(ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(32),
            ..Default::default()
        });
        assert_eq!(
            config
                .cache_policy_for_path("/claude/v1/messages")
                .policy
                .reported_usage
                .input
                .mode,
            ReportedUsageFieldMode::Raw
        );
        assert_eq!(
            config
                .cache_policy_for_path("/claude/v1/messages")
                .policy
                .reported_usage
                .final_cache_read_max_tokens,
            700_000
        );
        assert_eq!(
            config
                .cache_policy_for_path("/claude/cc/v1/messages")
                .policy
                .reported_usage
                .input
                .max_tokens,
            32
        );
        assert_eq!(
            config
                .cache_policy_for_path("/claude/cc/other")
                .policy
                .reported_usage
                .input
                .max_tokens,
            96
        );
        assert!(
            config
                .routes
                .route_mut("/claude/na")
                .reported_usage
                .is_none()
        );
        assert!(
            config
                .routes
                .route_mut("/claude/na")
                .reported_usage
                .is_none()
        );
    }

    #[test]
    fn legacy_defined_cache_routes_normalize_and_reject_unsafe_paths() {
        assert_eq!(
            normalize_defined_cache_route("dfcache/CC"),
            Some("/dfcache/cc".to_string())
        );
        assert_eq!(
            normalize_legacy_defined_cache_routes(&[
                "/dfcache/aa".to_string(),
                "/dfcache/aa/".to_string(),
                "dfcache/bb".to_string(),
            ]),
            vec!["/dfcache/aa".to_string(), "/dfcache/bb".to_string()]
        );
        assert_eq!(normalize_defined_cache_route("/cc"), None);
        let legacy_route = ["/define", "cache/aa"].concat();
        assert_eq!(normalize_defined_cache_route(&legacy_route), None);
        assert_eq!(normalize_defined_cache_route("/dfcache/a/b"), None);
        assert_eq!(normalize_defined_cache_route("/dfcache/a?b"), None);
    }

    #[test]
    fn cache_policy_keeps_legacy_reported_usage_path_override_after_template_refactor() {
        let current_high_cache_reported_usage = ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::raw(),
            ..ReportedUsagePathPolicy::default()
        };
        let mut config = Config {
            reported_usage: ReportedUsageConfig {
                default: ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::raw(),
                    ..ReportedUsagePathPolicy::default()
                },
            },
            cache_policy: CachePolicyConfig {
                default: CacheRoutePolicyPatch {
                    cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                    reported_usage: Some(current_high_cache_reported_usage.clone()),
                    ..CacheRoutePolicyPatch::default()
                },
                current_high_cache: CacheRoutePolicyPatch {
                    cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                    reported_usage: Some(current_high_cache_reported_usage),
                    ..CacheRoutePolicyPatch::default()
                },
                ..CachePolicyConfig::default()
            },
            ..Config::default()
        };

        config.routes.route_mut("/claude/ha").reported_usage = Some(ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(500),
            cache_creation: ReportedUsageFieldPolicy::sample_target(150_000),
            ..ReportedUsagePathPolicy::default()
        });
        config.routes.route_mut("/claude/ha").cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
            ..CacheRoutePolicyPatch::default()
        };
        let ha = config.cache_policy_for_path("/claude/ha/v1/messages");
        assert_eq!(
            ha.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(
            ha.policy.reported_usage.input.mode,
            ReportedUsageFieldMode::SampleMax
        );
        assert_eq!(ha.policy.reported_usage.input.max_tokens, 500);
        assert_eq!(
            ha.policy.reported_usage.cache_creation.mode,
            ReportedUsageFieldMode::SampleTarget
        );
        assert_eq!(
            ha.policy.reported_usage.cache_creation.target_tokens,
            150_000
        );

        config
            .routes
            .route_mut(&"/claude/ha".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
            reported_usage: Some(ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(42),
                ..ReportedUsagePathPolicy::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };

        let explicit_ha = config.cache_policy_for_path("/claude/ha/v1/messages");
        assert_eq!(explicit_ha.policy.reported_usage.input.max_tokens, 42);
    }

    #[test]
    fn cache_policy_preserves_cache_type_only_override() {
        let mut config = Config::default();
        config.routes.route_mut(&"/tool".to_string()).cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::PrefixTool),
            ..CacheRoutePolicyPatch::default()
        };

        assert!(
            config
                .routes
                .routes
                .iter()
                .any(|route| route.prefix == "/tool")
        );

        let resolved = config.cache_policy_for_path("/tool/v1/messages");
        assert_eq!(resolved.namespace.as_deref(), Some("/tool"));
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::PrefixTool
        );
        assert!(!resolved.policy.reported_usage.enabled);
        assert!(
            !resolved
                .policy
                .reported_usage
                .skip_non_stream_usage_projection
        );

        let inherited = config.cache_policy_for_path("/claude/cc/v1/messages");
        assert_eq!(inherited.namespace, None);
        assert_eq!(
            inherited.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
    }

    #[test]
    fn prefix_tool_cache_policy_defaults_match_current_behavior() {
        let policy = PrefixToolCachePolicy::default();

        assert_eq!(policy.coverage_ratio, 1.0);
        assert_eq!(policy.max_coverage_tokens, 0);
        assert!(policy.incremental_create_enabled);
        assert_eq!(policy.max_new_creation_tokens_per_request, 0);
        assert!(!policy.cache_current_user_stable_prefix);
        assert_eq!(policy.current_user_stable_prefix_max_tokens, 0);
        assert_eq!(policy.reported_input_min_tokens, 32);
        assert_eq!(policy.reported_input_max_tokens, 4_096);
    }

    #[test]
    fn stable_segment_cache_policy_defaults_match_design() {
        let policy = StableSegmentCachePolicy::default();

        assert_eq!(policy.coverage_ratio, 0.9);
        assert_eq!(policy.max_coverage_tokens, 120_000);
        assert_eq!(policy.min_total_input_tokens, 4_096);
        assert_eq!(policy.min_segment_tokens, 1_024);
        assert!(policy.incremental_create_enabled);
        assert_eq!(policy.max_new_creation_tokens_per_request, 30_000);
        assert!(policy.include_tools);
        assert!(policy.include_system);
        assert!(policy.include_history);
        assert_eq!(policy.history_message_limit, 40);
        assert!(policy.honor_explicit_cache_control);
        assert!(policy.auto_cache_system);
        assert!(policy.auto_cache_tools);
        assert!(policy.auto_cache_history_message_ends);
        assert!(!policy.cache_current_user_stable_prefix);
        assert_eq!(policy.current_user_stable_prefix_max_tokens, 0);
        assert_eq!(policy.default_ttl_secs, 300);
        assert_eq!(policy.extended_ttl_secs, 3_600);
        assert_eq!(policy.reported_input_min_tokens, 32);
        assert_eq!(policy.reported_input_max_tokens, 256);
    }

    #[test]
    fn stable_segment_cache_amplification_defaults_are_disabled() {
        let policy = StableSegmentCachePolicy::default();
        assert_eq!(policy.token_scale, 1.0);
        assert!(!policy.amplifies_cache());
        assert!(!policy.uplifts_output());
        assert_eq!(policy.final_cache_read_max_tokens, 0);
        assert_eq!(policy.final_cache_creation_max_tokens, 0);
        assert_eq!(policy.final_output_max_tokens, 0);
    }

    #[test]
    fn stable_segment_cache_amplification_fields_patch_and_normalize() {
        let patch: StableSegmentCachePolicyPatch = serde_json::from_value(serde_json::json!({
            "tokenScale": 2.5,
            "maxSimulatedInputTokens": 300000,
            "capJitterMinTokens": 20000,
            "capJitterMaxTokens": 10000,
            "scaleMinInputTokens": 8000,
            "outputUpliftPercent": 150,
            "outputUpliftMinTokens": 600,
            "finalCacheReadMaxTokens": 400000,
            "finalCacheReadJitterMinTokens": 1000,
            "finalCacheReadJitterMaxTokens": 5000,
            "finalCacheCreationMaxTokens": 60000,
            "finalOutputMaxTokens": 32000
        }))
        .expect("deserialize patch");
        assert!(
            patch.validate_raw("stableSegment").is_err(),
            "capJitter 最小值大于最大值应拒绝"
        );

        let policy = patch.apply_to(StableSegmentCachePolicy::default());
        assert_eq!(policy.token_scale, 2.5);
        assert!(policy.amplifies_cache());
        assert_eq!(policy.max_simulated_input_tokens, 300_000);
        assert_eq!(
            (policy.cap_jitter_min_tokens, policy.cap_jitter_max_tokens),
            (10_000, 20_000)
        );
        assert_eq!(policy.scale_min_input_tokens, 8_000);
        assert_eq!(policy.output_uplift_percent, 150);
        assert_eq!(policy.output_uplift_min_tokens, 600);
        assert_eq!(policy.final_cache_read_max_tokens, 400_000);
        assert_eq!(policy.final_cache_creation_max_tokens, 60_000);
        assert_eq!(policy.final_output_max_tokens, 32_000);
        assert!(policy.validate("stableSegment").is_ok());
    }

    #[test]
    fn stable_segment_cache_amplification_rejects_out_of_range_values() {
        for (field, value) in [
            ("tokenScale", serde_json::json!(3.5)),
            ("tokenScale", serde_json::json!(0.5)),
            ("outputUpliftPercent", serde_json::json!(250)),
            ("finalCacheReadMaxTokens", serde_json::json!(-1)),
            ("scaleMinInputTokens", serde_json::json!(-5)),
        ] {
            let patch: StableSegmentCachePolicyPatch =
                serde_json::from_value(serde_json::json!({ field: value })).expect("deserialize");
            assert!(
                patch.validate_raw("stableSegment").is_err(),
                "{field} 越界应拒绝"
            );
        }
        let normalized = StableSegmentCachePolicy {
            token_scale: 9.0,
            output_uplift_percent: 900,
            ..StableSegmentCachePolicy::default()
        }
        .normalized();
        assert_eq!(normalized.token_scale, 3.0);
        assert_eq!(normalized.output_uplift_percent, 200);
    }

    #[test]
    fn stable_segment_cache_policy_deserializes_template_and_path_patch() {
        let mut config: Config = Config::from_json_value(serde_json::json!({
            "cachePolicy": {
                "stableSegmentCache": {
                    "reportedUsage": {
                        "skipNonStreamUsageProjection": true
                    },
                    "stableSegment": {
                        "coverageRatio": 0.8,
                        "maxCoverageTokens": 90000,
                        "minTotalInputTokens": 3000,
                        "minSegmentTokens": 700,
                        "historyMessageLimit": 20,
                        "reportedInputMaxTokens": 192
                    }
                },
                "pathOverrides": {
                    "/dfcache/stable": {
                        "cacheType": "stable_segment_cache",
                        "routeNamespace": true,
                        "stableSegment": {
                            "coverageRatio": 0.6,
                            "maxNewCreationTokensPerRequest": 12000,
                            "reportedInputMinTokens": 48
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        config.routes = config.routes.with_builtin_path_defaults();

        let builtin = config.cache_policy_for_path("/claude/cc/v1/messages");
        assert_eq!(
            builtin.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );

        let resolved = config.cache_policy_for_path("/claude/stable/v1/messages");
        assert_eq!(resolved.namespace.as_deref(), Some("/claude/stable"));
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::StableSegmentCache
        );
        assert!(!resolved.policy.simulation.enabled);
        assert!(!resolved.policy.creation_control.enabled);
        assert!(
            resolved
                .policy
                .reported_usage
                .skip_non_stream_usage_projection
        );
        assert_eq!(resolved.policy.stable_segment.coverage_ratio, 0.6);
        assert_eq!(resolved.policy.stable_segment.max_coverage_tokens, 90_000);
        assert_eq!(resolved.policy.stable_segment.min_total_input_tokens, 3_000);
        assert_eq!(resolved.policy.stable_segment.min_segment_tokens, 700);
        assert_eq!(resolved.policy.stable_segment.history_message_limit, 20);
        assert_eq!(
            resolved
                .policy
                .stable_segment
                .max_new_creation_tokens_per_request,
            12_000
        );
        assert_eq!(resolved.policy.stable_segment.reported_input_min_tokens, 48);
        assert_eq!(
            resolved.policy.stable_segment.reported_input_max_tokens,
            192
        );
    }

    #[test]
    fn prefix_tool_plus_policy_resolves_template_and_path_override() {
        let mut config: Config = Config::from_json_value(serde_json::json!({
            "cachePolicy": {
                "prefixToolPlus": {
                    "hitShaping": { "enabled": true },
                    "prefixToolPlus": {
                        "coverageRatio": 0.8,
                        "shaping": { "cacheRead": { "multiplier": 2.5 } }
                    }
                },
                "pathOverrides": {
                    "/dfcache/plus": { "cacheType": "prefix_tool_plus" },
                    "/dfcache/plus-custom": {
                        "cacheType": "prefix_tool_plus",
                        "prefixToolPlus": {
                            "creationFrequency": { "enabled": true, "minSuccessfulRequestsBetweenCreation": 5 },
                            "suppressedCreationTarget": "cache_read",
                            "shaping": { "cacheCreation": { "multiplier": 3, "maxTokens": 50000 } },
                            "nonStream": { "mode": "raw" },
                            "smallRequest": { "enabled": true, "maxInputTokens": 2048, "disableCache": true }
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        config.cache_policy = config.cache_policy.normalized();
        config
            .routes
            .validate_with_config(&config)
            .expect("valid plus policy");

        let template = config.cache_policy_for_path("/claude/plus/v1/messages");
        assert_eq!(template.namespace.as_deref(), Some("/claude/plus"));
        assert_eq!(
            template.policy.cache_type,
            PromptCacheStrategyType::PrefixToolPlus
        );
        assert_eq!(template.policy.prefix_tool_plus.coverage_ratio, 0.8);
        assert_eq!(
            template
                .policy
                .prefix_tool_plus
                .shaping
                .cache_read
                .multiplier,
            2.5
        );
        // Plus 策略自带整形，不叠加 hitShaping / reportedUsage。
        assert!(!template.policy.hit_shaping.enabled);
        assert!(!template.policy.reported_usage.enabled);

        let custom = config.cache_policy_for_path("/claude/plus-custom/v1/messages");
        let plus = custom.policy.prefix_tool_plus;
        assert!(plus.creation_frequency.enabled);
        assert_eq!(
            plus.creation_frequency
                .min_successful_requests_between_creation,
            5
        );
        assert_eq!(
            plus.suppressed_creation_target,
            SuppressedCreationTarget::CacheRead
        );
        assert_eq!(plus.shaping.cache_creation.multiplier, 3.0);
        assert_eq!(plus.shaping.cache_creation.max_tokens, 50_000);
        // 路径级参数整体替换模板。
        assert_eq!(plus.shaping.cache_read.multiplier, 1.0);
        assert_eq!(
            plus.non_stream.mode,
            crate::config::prefix_tool_plus::UsageShapingProfileMode::Raw
        );
        assert!(plus.small_request.enabled && plus.small_request.disable_cache);
        assert_eq!(plus.small_request.max_input_tokens, 2_048);
    }

    #[test]
    fn bounded_high_cache_policy_resolves_own_template_and_path_override() {
        let mut config: Config = Config::from_json_value(serde_json::json!({
            "cachePolicy": {
                "default": { "hitShaping": { "enabled": true, "minCostRatio": 0.9 } },
                "currentHighCache": { "hitShaping": { "targetHitRatio": 0.6 } },
                "boundedHighCache": {
                    "simulation": { "enabled": true, "tokenScale": 2.0 },
                    "hitShaping": { "enabled": true, "targetHitRatio": 0.95, "minCostRatio": 0.3 }
                },
                "pathOverrides": {
                    "/dfcache/bounded": { "cacheType": "bounded_high_cache" },
                    "/dfcache/bounded-custom": {
                        "cacheType": "bounded_high_cache",
                        "hitShaping": { "maxReadMultiplier": 5.0 },
                        "reportedUsage": {
                            "input": { "mode": "sample-max", "maxTokens": 500 }
                        }
                    },
                    "/dfcache/current": { "cacheType": "current_high_cache" }
                }
            }
        }))
        .expect("deserialize config");
        config.cache_policy = config.cache_policy.normalized();
        config
            .routes
            .validate_with_config(&config)
            .expect("valid bounded policy");

        let template = config.cache_policy_for_path("/claude/bounded/v1/messages");
        assert_eq!(
            template.policy.cache_type,
            PromptCacheStrategyType::BoundedHighCache
        );
        assert!(template.policy.cache_type.uses_high_cache_simulation());
        // 只取自己的模板，不继承 default / currentHighCache。
        assert_eq!(template.policy.hit_shaping.target_hit_ratio, 0.95);
        assert_eq!(template.policy.hit_shaping.min_cost_ratio, 0.3);
        assert_eq!(template.policy.simulation.token_scale, 2.0);

        let custom = config.cache_policy_for_path("/claude/bounded-custom/v1/messages");
        assert_eq!(custom.namespace.as_deref(), Some("/claude/bounded-custom"));
        assert_eq!(custom.policy.hit_shaping.max_read_multiplier, 5.0);
        assert_eq!(custom.policy.hit_shaping.target_hit_ratio, 0.95);
        assert_eq!(custom.policy.reported_usage.input.max_tokens, 500);

        // current_high_cache 不受新模板影响。
        let current = config.cache_policy_for_path("/claude/current/v1/messages");
        assert_eq!(
            current.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(current.policy.hit_shaping.target_hit_ratio, 0.6);
        assert_eq!(current.policy.hit_shaping.min_cost_ratio, 0.9);

        let serialized = serde_json::to_value(PromptCacheStrategyType::BoundedHighCache)
            .expect("serialize strategy");
        assert_eq!(serialized, serde_json::json!("bounded_high_cache"));
    }

    #[test]
    fn prefix_tool_plus_policy_rejects_invalid_path_override() {
        let config: Config = Config::from_json_value(serde_json::json!({
            "cachePolicy": {
                "pathOverrides": {
                    "/dfcache/plus": {
                        "cacheType": "prefix_tool_plus",
                        "prefixToolPlus": {
                            "shaping": { "output": { "minTokens": 10, "maxTokens": 5 } }
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        let err = config
            .routes
            .validate_with_config(&config)
            .expect_err("min > max should fail");
        assert!(err.contains("prefixToolPlus.shaping.output"), "{err}");
    }

    #[test]
    fn prefix_tool_cache_policy_deserializes_template_and_path_patch() {
        let mut config: Config = Config::from_json_value(serde_json::json!({
            "cachePolicy": {
                "prefixTool": {
                    "reportedUsage": {
                        "skipNonStreamUsageProjection": true
                    },
                    "prefixTool": {
                        "coverageRatio": 0.75,
                        "maxCoverageTokens": 12000,
                        "incrementalCreateEnabled": true,
                        "maxNewCreationTokensPerRequest": 3000,
                        "cacheCurrentUserStablePrefix": true,
                        "currentUserStablePrefixMaxTokens": 1500,
                        "reportedInputMinTokens": 64,
                        "reportedInputMaxTokens": 2048
                    }
                },
                "pathOverrides": {
                    "/dfcache/pool-param": {
                        "cacheType": "prefix_tool",
                        "prefixTool": {
                            "coverageRatio": 0.5,
                            "maxNewCreationTokensPerRequest": 1000,
                            "reportedInputMinTokens": 128
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        config.routes = config.routes.with_builtin_path_defaults();

        let template = config.cache_policy_for_path("/claude/cc/v1/messages");
        assert_eq!(
            template.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );

        let resolved = config.cache_policy_for_path("/claude/pool-param/v1/messages");
        assert_eq!(resolved.namespace.as_deref(), Some("/claude/pool-param"));
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::PrefixTool
        );
        assert!(
            resolved
                .policy
                .reported_usage
                .skip_non_stream_usage_projection
        );
        assert_eq!(resolved.policy.prefix_tool.coverage_ratio, 0.5);
        assert_eq!(resolved.policy.prefix_tool.max_coverage_tokens, 12_000);
        assert_eq!(
            resolved
                .policy
                .prefix_tool
                .max_new_creation_tokens_per_request,
            1_000
        );
        assert!(resolved.policy.prefix_tool.cache_current_user_stable_prefix);
        assert_eq!(
            resolved
                .policy
                .prefix_tool
                .current_user_stable_prefix_max_tokens,
            1_500
        );
        assert_eq!(resolved.policy.prefix_tool.reported_input_min_tokens, 128);
        assert_eq!(resolved.policy.prefix_tool.reported_input_max_tokens, 2_048);
    }

    #[test]
    fn prefix_tool_cache_policy_rejects_invalid_values() {
        let config: Config = Config::from_json_value(serde_json::json!({
            "cachePolicy": {
                "pathOverrides": {
                    "/dfcache/bad": {
                        "cacheType": "prefix_tool",
                        "prefixTool": {
                            "coverageRatio": 1.5
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");

        let err = config
            .routes
            .validate_with_config(&config)
            .expect_err("invalid coverage ratio should fail");
        assert!(err.contains("coverageRatio"));

        let invalid_range: Config = Config::from_json_value(serde_json::json!({
            "cachePolicy": {
                "pathOverrides": {
                    "/dfcache/bad-range": {
                        "cacheType": "prefix_tool",
                        "prefixTool": {
                            "reportedInputMinTokens": 4096,
                            "reportedInputMaxTokens": 32
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");

        let err = invalid_range
            .routes
            .validate_with_config(&invalid_range)
            .expect_err("invalid reported input range should fail");
        assert!(err.contains("reportedInputMinTokens"));
    }

    #[test]
    fn cache_policy_resolves_path_creation_control_override() {
        let mut config = Config {
            prompt_cache_creation_control: PromptCacheCreationControlConfig {
                enabled: true,
                scope_mode: PromptCacheCreationControlScopeMode::ConversationModel,
                min_successful_requests_between_creation: 7,
                min_creation_interval_secs: 120,
                min_creation_delta_tokens: 30000,
                max_creation_tokens_per_event: 40000,
                creation_budget_window_secs: 600,
                max_creation_tokens_per_window: 200000,
                expire_after_idle_secs: 7200,
            },
            ..Config::default()
        };
        config
            .routes
            .route_mut(&"/claude/team-a".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            creation_control: Some(PromptCacheCreationControlConfig {
                enabled: true,
                scope_mode: PromptCacheCreationControlScopeMode::CredentialConversationModel,
                min_successful_requests_between_creation: 2,
                min_creation_interval_secs: 30,
                min_creation_delta_tokens: 8000,
                max_creation_tokens_per_event: 12000,
                creation_budget_window_secs: 180,
                max_creation_tokens_per_window: 50000,
                expire_after_idle_secs: 900,
            }),
            ..CacheRoutePolicyPatch::default()
        };

        let overridden = config.cache_policy_for_path("/claude/team-a/v1/messages");
        assert_eq!(overridden.namespace.as_deref(), Some("/claude/team-a"));
        assert_eq!(
            overridden.policy.creation_control.scope_mode,
            PromptCacheCreationControlScopeMode::CredentialConversationModel
        );
        assert_eq!(
            overridden
                .policy
                .creation_control
                .min_successful_requests_between_creation,
            2
        );
        assert_eq!(
            overridden
                .policy
                .creation_control
                .min_creation_interval_secs,
            30
        );

        let inherited = config.cache_policy_for_path("/claude/cc/v1/messages");
        assert_eq!(inherited.namespace, None);
        assert_eq!(
            inherited
                .policy
                .creation_control
                .min_successful_requests_between_creation,
            7
        );
        assert_eq!(
            inherited.policy.creation_control.min_creation_interval_secs,
            120
        );
    }

    #[test]
    fn cache_policy_reported_usage_only_override_does_not_split_cache_scope() {
        let mut config = Config::default();
        config
            .routes
            .route_mut(&"/reports".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            reported_usage: Some(ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(64),
                ..ReportedUsagePathPolicy::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };

        let resolved = config.cache_policy_for_path("/reports/v1/messages");

        assert_eq!(resolved.namespace, None);
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(resolved.policy.reported_usage.input.max_tokens, 64);
    }

    #[test]
    fn builtin_route_cache_strategy_is_config_driven() {
        let mut config = Config::default();
        config
            .routes
            .route_mut(&"/claude/cc".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::NoCache),
            ..CacheRoutePolicyPatch::default()
        };
        config
            .routes
            .route_mut(&"/claude/na".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
            route_namespace: Some(false),
            simulation: Some(CacheSimulationPolicyPatch {
                enabled: Some(true),
                target_read_ratio: Some(0.72),
                ..CacheSimulationPolicyPatch::default()
            }),
            reported_usage: Some(ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(77),
                ..ReportedUsagePathPolicy::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        config
            .routes
            .route_mut(&"/claude/ha".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
            route_namespace: Some(true),
            ..CacheRoutePolicyPatch::default()
        };

        let cc = config.cache_policy_for_path("/claude/cc/v1/messages");
        assert_eq!(cc.policy.cache_type, PromptCacheStrategyType::NoCache);
        assert_eq!(cc.namespace, None);
        assert!(!cc.policy.reported_usage.enabled);

        let na = config.cache_policy_for_path("/claude/na/v1/messages");
        assert_eq!(
            na.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(na.namespace, None);
        assert!(na.policy.simulation.enabled);
        assert_eq!(na.policy.simulation.target_read_ratio, 0.72);
        assert_eq!(na.policy.reported_usage.input.max_tokens, 77);

        let ha = config.cache_policy_for_path("/claude/ha/v1/messages");
        assert_eq!(
            ha.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(ha.namespace.as_deref(), Some("/claude/ha"));
    }

    #[test]
    fn cache_policy_builtin_defaults_do_not_overwrite_existing_path() {
        let mut routes = RoutesConfig::default();
        routes.route_mut("/claude/cc").cache_policy.cache_type =
            Some(PromptCacheStrategyType::PrefixTool);
        routes.route_mut("/claude/na").cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
            simulation: Some(CacheSimulationPolicyPatch {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut routes = routes.with_builtin_path_defaults();
        for prefix in ["/claude", "/claude/cc", "/claude/ha", "/claude/na"] {
            assert!(routes.routes.iter().any(|route| route.prefix == prefix));
        }
        assert_eq!(
            routes.route_mut("/claude/cc").cache_policy.cache_type,
            Some(PromptCacheStrategyType::PrefixTool)
        );
        assert_eq!(
            routes.route_mut("/claude/na").cache_policy.cache_type,
            Some(PromptCacheStrategyType::CurrentHighCache)
        );
        assert!(
            routes
                .route_mut("/claude/na")
                .cache_policy
                .simulation
                .is_some()
        );
    }

    #[test]
    fn default_task_quality_prompt_does_not_prime_internal_transcript_fingerprints() {
        for marker in [
            "readHash",
            "editHash",
            "bashHash",
            "Tool results:",
            "Tool results provided",
            "function_results",
        ] {
            assert!(
                !crate::config::prompt_injection::catalog::DEFAULT_TASK_QUALITY_PROMPT
                    .contains(marker),
                "default prompt must not teach the model internal marker {marker}"
            );
        }
    }

    #[test]
    fn cache_policy_legacy_defined_cache_routes_default_to_current_strategy() {
        let config =
            Config::from_json_value(serde_json::json!({"definedCacheRoutes": ["/dfcache/team-a"]}))
                .unwrap();

        let resolved = config.cache_policy_for_path("/claude/team-a/v1/messages");

        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(resolved.namespace.as_deref(), Some("/claude/team-a"));
    }

    #[test]
    fn cache_policy_validation_rejects_invalid_path_values() {
        let mut config = Config::default();
        config.routes.route_mut(&"/bad".to_string()).cache_policy = CacheRoutePolicyPatch {
            simulation: Some(CacheSimulationPolicyPatch {
                target_read_ratio: Some(1.5),
                ..CacheSimulationPolicyPatch::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };

        assert!(config.routes.validate_with_config(&config).is_err());

        let mut invalid_prefix = Config::default();
        invalid_prefix
            .routes
            .routes
            .push(crate::config::routes::RouteConfig::new(" "));
        assert!(
            invalid_prefix
                .routes
                .validate_with_config(&invalid_prefix)
                .is_err()
        );

        let mut invalid_creation_control = Config::default();
        invalid_creation_control
            .routes
            .route_mut(&"/bad-creation".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            creation_control: Some(PromptCacheCreationControlConfig {
                min_creation_delta_tokens: -1,
                ..PromptCacheCreationControlConfig::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        assert!(
            invalid_creation_control
                .routes
                .validate_with_config(&invalid_creation_control)
                .is_err()
        );

        let mut invalid_bounds = Config::default();
        invalid_bounds
            .routes
            .route_mut(&"/bad-bounds".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            bounds: Some(CacheBoundsPolicyPatch {
                entry_ttl_secs: Some(0),
                ..CacheBoundsPolicyPatch::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        assert!(
            invalid_bounds
                .routes
                .validate_with_config(&invalid_bounds)
                .is_err()
        );

        let mut invalid_stable_segment = Config::default();
        invalid_stable_segment
            .routes
            .route_mut(&"/bad-stable".to_string())
            .cache_policy = CacheRoutePolicyPatch {
            cache_type: Some(PromptCacheStrategyType::StableSegmentCache),
            stable_segment: Some(Box::new(StableSegmentCachePolicyPatch {
                coverage_ratio: Some(1.5),
                default_ttl_secs: Some(300),
                extended_ttl_secs: Some(60),
                ..StableSegmentCachePolicyPatch::default()
            })),
            ..CacheRoutePolicyPatch::default()
        };
        assert!(
            invalid_stable_segment
                .routes
                .validate_with_config(&invalid_stable_segment)
                .is_err()
        );
    }

    #[test]
    fn inference_attempt_budget_uses_compatible_default_and_preserves_explicit_value() {
        let historical: Config = Config::from_json_str("{}").unwrap();
        assert_eq!(historical.inference_upstream_max_attempts, 4);

        let explicit: Config =
            Config::from_json_str(r#"{"inferenceUpstreamMaxAttempts":7}"#).unwrap();
        assert_eq!(explicit.inference_upstream_max_attempts, 7);
    }
}
