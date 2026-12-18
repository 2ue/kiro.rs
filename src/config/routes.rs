//! 路由定义、预编译匹配与旧配置迁移。
use crate::common::contracts::platform::Platform;
use crate::common::serde_defaults::default_true;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::prompt_injection::{
    InjectionId, ItemOverride, ResolvedInjections, RouteFeatureOverride, RouteFeatureSet,
};
use super::{
    CachePolicyConfig, CacheRoutePolicy, CacheRoutePolicyPatch, Config, PromptCacheStrategyType,
    ReportedUsageConfig, ReportedUsageFieldPolicy, ReportedUsagePathPolicy,
    ResolvedCacheRoutePolicy, RouteRuleMode, platform_cache_strategies,
    platform_supports_cache_strategy, resolve_cache_policy_for_route,
};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RouteRule {
    #[serde(default)]
    pub mode: RouteRuleMode,
    #[serde(default)]
    pub rules: Vec<String>,
}
impl RouteRule {
    pub fn allows_account(&self, id: u64) -> bool {
        let matched = self
            .rules
            .iter()
            .any(|rule| rule.trim() == "*" || rule.trim() == id.to_string());
        self.allows_match(matched)
    }
    pub fn allows_match(&self, matched: bool) -> bool {
        match self.mode {
            RouteRuleMode::AllowAll => true,
            RouteRuleMode::AllowList => matched,
            RouteRuleMode::DenyList => !matched,
        }
    }
}

fn is_default_platform(platform: &Platform) -> bool {
    *platform == Platform::default()
}

/// 平台的路由命名空间。路由键（配置里的 `prefix`）就是客户端访问的地址前缀，一律以平台开头：
/// `/claude`、`/gemini` 是各平台的默认路由，`/claude/{name}`、`/gemini/{name}` 是命名路由。
pub fn platform_route_namespace(platform: Platform) -> String {
    format!("/{}", platform.as_str())
}

/// 路由前缀（或请求路径）所属的平台：第一段是哪个平台的命名空间就归哪个平台，都不是时为 `None`。
pub fn platform_for_route_prefix(prefix: &str) -> Option<Platform> {
    let prefix = normalize_route_prefix(prefix);
    Platform::ALL.into_iter().find(|platform| {
        let namespace = platform_route_namespace(*platform);
        prefix == namespace
            || prefix
                .strip_prefix(namespace.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// 不能用作路由名的段：它们是默认路由下接口路径的第一段。`/claude/v1/...`、`/claude/api/hello`、
/// `/gemini/v1beta/...` 都是默认路由的接口，不是名为 `v1`、`api`、`v1beta` 的路由。
pub const RESERVED_ROUTE_NAMES: [&str; 3] = ["v1", "v1beta", "api"];

/// 路由名：1–64 个小写字母、数字、`.`、`_`、`-`。
fn valid_route_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !matches!(name, "." | "..")
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouteConfig {
    /// 稳定标识。控制台用它拼 URL、做引用；前缀是入口地址，可能重命名。
    /// 旧配置没有这个字段时为 0，加载与保存时由 `assign_route_ids` 补齐。
    #[serde(default)]
    pub id: u64,
    /// 路由键，也就是客户端访问的地址前缀：`/{平台}`（该平台的默认路由）或 `/{平台}/{路由名}`。
    pub prefix: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 路由的平台：一条路由只服务一个平台，入口协议、模型列表与模型规则、可选的缓存策略、调度的账号
    /// 都由它决定。平台由前缀决定（`platform_for_route_prefix`），读入配置时按前缀设置，校验时要求两者
    /// 一致；这个字段只是把结果带在路由上。Claude 路由不写出它。
    #[serde(default, skip_serializing_if = "is_default_platform")]
    pub platform: Platform,
    /// A nonzero route limit can only narrow the global attempt budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_max_attempts: Option<u32>,
    #[serde(default)]
    pub cache_policy: CacheRoutePolicyPatch,
    #[serde(default)]
    pub reported_usage: Option<ReportedUsagePathPolicy>,
    #[serde(default)]
    pub features: RouteFeatureOverride,
    #[serde(default)]
    pub prompt_injection: BTreeMap<InjectionId, ItemOverride>,
    #[serde(default)]
    pub account_rule: RouteRule,
    #[serde(default)]
    pub model_rule: RouteRule,
}
impl RouteConfig {
    /// 这条路由是否服务某个平台的请求：路由启用，并且属于这个平台。
    pub fn enabled_for_platform(&self, platform: Platform) -> bool {
        self.enabled && self.platform == platform
    }

    /// 路由选用的缓存策略类型（没写 `cacheType` 时是默认策略）。
    pub fn cache_strategy_type(&self) -> PromptCacheStrategyType {
        self.cache_policy.explicit_cache_type()
    }

    pub fn new(prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        Self {
            id: 0,
            name: prefix.clone(),
            platform: platform_for_route_prefix(&prefix).unwrap_or_default(),
            prefix,
            enabled: true,
            retry_max_attempts: None,
            cache_policy: Default::default(),
            reported_usage: None,
            features: Default::default(),
            prompt_injection: Default::default(),
            account_rule: Default::default(),
            model_rule: Default::default(),
        }
    }
}

/// JSON 直接使用 routes 数组，Rust 保留配置容器。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(transparent)]
pub struct RoutesConfig {
    pub routes: Vec<RouteConfig>,
}
/// 读入时按前缀设置每条路由的平台。路由上写了 `platform` 但与前缀所属的平台不一致时报错，不会悄悄改掉。
impl<'de> Deserialize<'de> for RoutesConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = Vec::<Value>::deserialize(deserializer)?;
        let mut routes = Vec::with_capacity(raw.len());
        for value in raw {
            let declared = value.get("platform").is_some();
            let mut route: RouteConfig =
                serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            if let Some(platform) = platform_for_route_prefix(&route.prefix) {
                if declared && route.platform != platform {
                    return Err(serde::de::Error::custom(format!(
                        "路由 {} 的前缀属于平台 {}，platform 不能写成 {}",
                        route.prefix,
                        platform.as_str(),
                        route.platform.as_str()
                    )));
                }
                route.platform = platform;
            }
            routes.push(route);
        }
        Ok(Self { routes })
    }
}
impl Default for RoutesConfig {
    fn default() -> Self {
        Self { routes: Vec::new() }.with_builtin_path_defaults()
    }
}

/// 内置路由：Claude 的默认路由与三条预设路由，不可删除。其余路由（包括 Gemini 的默认路由）按需新建。
pub const BUILTIN_ROUTE_PREFIXES: [&str; 4] = ["/claude", "/claude/cc", "/claude/ha", "/claude/na"];
/// 内置的默认路由。
pub const DEFAULT_ROUTE_PREFIX: &str = BUILTIN_ROUTE_PREFIXES[0];
const CC_ROUTE_PREFIX: &str = BUILTIN_ROUTE_PREFIXES[1];
const HA_ROUTE_PREFIX: &str = BUILTIN_ROUTE_PREFIXES[2];
const NA_ROUTE_PREFIX: &str = BUILTIN_ROUTE_PREFIXES[3];

/// 去掉首尾空白与多余的斜杠，补上开头的 `/`；空输入返回空串（不是有效的路由键）。
pub fn normalize_route_prefix(prefix: &str) -> String {
    let prefix = prefix.trim().trim_matches('/');
    if prefix.is_empty() {
        String::new()
    } else {
        format!("/{prefix}")
    }
}

pub fn is_builtin_route_prefix(prefix: &str) -> bool {
    BUILTIN_ROUTE_PREFIXES.contains(&prefix)
}

/// 路由前缀合法性，返回归一化后的前缀。前缀必须是 `/{平台}`（该平台的默认路由）或 `/{平台}/{name}`：
/// name 为 1–64 个小写字母、数字、`.`、`_`、`-`，且不能是接口路径的第一段（`RESERVED_ROUTE_NAMES`）。
pub fn validate_route_prefix(prefix: &str) -> Result<String, String> {
    let normalized = normalize_route_prefix(prefix);
    let Some(platform) = platform_for_route_prefix(&normalized) else {
        let namespaces = Platform::ALL
            .into_iter()
            .map(platform_route_namespace)
            .collect::<Vec<_>>();
        return Err(format!(
            "路由前缀必须以平台开头（{}），例如 /claude/team：{prefix:?} 不是有效的前缀。不带平台的旧写法（\"\"、/cc、/dfcache/team）需要先迁移，步骤见 docs/platform-refactor/08-平台维度.md 第 10 节",
            namespaces.join("、")
        ));
    };
    let namespace = platform_route_namespace(platform);
    // 路由名统一成小写。
    let name = normalized[namespace.len()..]
        .trim_start_matches('/')
        .to_ascii_lowercase();
    if name.is_empty() {
        return Ok(namespace);
    }
    if valid_route_name(&name) && !RESERVED_ROUTE_NAMES.contains(&name.as_str()) {
        return Ok(format!("{namespace}/{name}"));
    }
    Err(format!(
        "路由前缀必须是 {namespace} 或 {namespace}/{{name}}，name 只允许小写字母、数字、点、下划线或短横线（1–64 个字符），且不能是 {}：{prefix}",
        RESERVED_ROUTE_NAMES.join("、")
    ))
}
fn prefix_matches(prefix: &str, endpoint: &str) -> bool {
    !prefix.is_empty()
        && (endpoint == prefix
            || endpoint
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/')))
}
impl RoutesConfig {
    /// 给没有 id 的路由分配 id：取现有最大 id 顺延，保证已有 id 不变。重复 id 视为无效。
    pub fn assign_route_ids(mut self) -> Self {
        let mut next = self.routes.iter().map(|route| route.id).max().unwrap_or(0);
        for route in &mut self.routes {
            if route.id == 0 {
                next = next.saturating_add(1);
                route.id = next;
            }
        }
        self
    }
    pub fn route_by_id(&self, id: u64) -> Option<&RouteConfig> {
        self.routes.iter().find(|route| route.id == id)
    }
    pub fn with_builtin_path_defaults(mut self) -> Self {
        for prefix in BUILTIN_ROUTE_PREFIXES {
            if self
                .routes
                .iter()
                .any(|route| normalize_route_prefix(&route.prefix) == prefix)
            {
                continue;
            }
            let mut route = RouteConfig::new(prefix);
            route.cache_policy.cache_type = Some(if prefix == NA_ROUTE_PREFIX {
                PromptCacheStrategyType::NoCache
            } else {
                PromptCacheStrategyType::CurrentHighCache
            });
            route.cache_policy.route_namespace = Some(false);
            if prefix == CC_ROUTE_PREFIX || prefix == HA_ROUTE_PREFIX {
                let mut policy = ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::sample_input_max(96),
                    ..Default::default()
                };
                if prefix == CC_ROUTE_PREFIX {
                    policy.cache_creation =
                        ReportedUsageFieldPolicy::sample_target_with_multiplier(3_000, 1.2);
                }
                route.reported_usage = Some(policy);
            }
            self.routes.push(route);
        }
        self.assign_route_ids()
    }
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        let mut seen_ids = BTreeSet::new();
        for route in &self.routes {
            let prefix = validate_route_prefix(&route.prefix)?;
            if !seen.insert(prefix.clone()) {
                return Err(format!("重复路由前缀: {prefix}"));
            }
            if route.id > i64::MAX as u64 {
                return Err(format!("路由 {prefix} 的 id 超出数据库范围"));
            }
            if route.retry_max_attempts.is_some_and(|limit|
                !(1..=crate::common::inference_attempt_budget::MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS).contains(&limit)
            ) {
                return Err(format!("路由 {prefix} 的 retryMaxAttempts 必须在 1 到 10 之间"));
            }
            if route.id != 0 && !seen_ids.insert(route.id) {
                return Err(format!("重复路由 id: {}", route.id));
            }
            // 平台由前缀决定：/claude 下的是 Claude 路由，/gemini 下的是 Gemini 路由。
            if platform_for_route_prefix(&prefix) != Some(route.platform) {
                let namespace = platform_route_namespace(route.platform);
                return Err(format!(
                    "路由 {prefix} 的平台是 {}，前缀必须是 {namespace} 或 {namespace}/{{name}}",
                    route.platform.as_str()
                ));
            }
            if route
                .account_rule
                .rules
                .iter()
                .any(|id| id.trim() != "*" && id.trim().parse::<u64>().is_err())
            {
                return Err(format!("路由 {prefix} 的账号规则必须为账号 id 或 *"));
            }
        }
        for prefix in BUILTIN_ROUTE_PREFIXES {
            if !seen.contains(prefix) {
                return Err(format!("内置路由不可删除: {prefix}"));
            }
        }
        self.validate_platform_strategies()
    }
    /// 路由 → 平台 → 策略：路由绑定的每个平台都必须绑定了路由选用的缓存策略。
    pub fn validate_platform_strategies(&self) -> Result<(), String> {
        self.validate_platform_strategies_with(
            platform_supports_cache_strategy,
            platform_cache_strategies,
        )
    }
    fn validate_platform_strategies_with(
        &self,
        supports: impl Fn(Platform, PromptCacheStrategyType) -> bool,
        available: impl Fn(Platform) -> Vec<PromptCacheStrategyType>,
    ) -> Result<(), String> {
        for route in &self.routes {
            let strategy = route.cache_strategy_type();
            let platform = route.platform;
            if supports(platform, strategy) {
                continue;
            }
            let prefix = normalize_route_prefix(&route.prefix);
            let choices = available(platform)
                .into_iter()
                .map(PromptCacheStrategyType::as_str)
                .collect::<Vec<_>>();
            return Err(format!(
                "路由 {prefix} 的缓存策略 {} 没有绑定平台 {}；该平台可选的策略：{}",
                strategy.as_str(),
                platform.as_str(),
                if choices.is_empty() {
                    "无".to_string()
                } else {
                    choices.join("、")
                },
            ));
        }
        Ok(())
    }
    pub fn validate_with_config(&self, config: &Config) -> Result<(), String> {
        self.validate()?;
        for route in &self.routes {
            route.cache_policy.validate(
                &format!("路由 {}", route.prefix),
                config.legacy_cache_route_policy_default(),
            )?;
            if let Some(policy) = &route.reported_usage {
                policy.validate("路由上报策略")?;
            }
            super::prompt_injection::RouteFeaturesConfig {
                defaults: route.features.apply(config.route_features.defaults),
            }
            .validate()?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn compile(&self) -> CompiledRoutes {
        self.compile_with_config(&Config::default())
    }
    pub fn compile_with_config(&self, config: &Config) -> CompiledRoutes {
        self.compile_with_policy(
            config,
            config.legacy_cache_route_policy_default(),
            &config.cache_policy,
            &config.reported_usage,
        )
    }
    pub fn compile_with_policy(
        &self,
        config: &Config,
        base: CacheRoutePolicy,
        cache: &CachePolicyConfig,
        reported: &ReportedUsageConfig,
    ) -> CompiledRoutes {
        self.compile_reusing(config, base, cache, reported, None)
    }

    pub(super) fn compile_changes(&self, config: &Config, previous: &Config) -> CompiledRoutes {
        let base = config.legacy_cache_route_policy_default();
        let reuse = previous.compiled_routes.as_deref().filter(|_| {
            base == previous.legacy_cache_route_policy_default()
                && previous.cache_policy == config.cache_policy
                && previous.reported_usage == config.reported_usage
                && previous.route_features == config.route_features
                && previous.compat_profile == config.compat_profile
                && previous.prompt_injection == config.prompt_injection
        });
        self.compile_reusing(
            config,
            base,
            &config.cache_policy,
            &config.reported_usage,
            reuse,
        )
    }

    fn compile_reusing(
        &self,
        config: &Config,
        base: CacheRoutePolicy,
        cache: &CachePolicyConfig,
        reported: &ReportedUsageConfig,
        reuse: Option<&CompiledRoutes>,
    ) -> CompiledRoutes {
        let previous: BTreeMap<_, _> = reuse
            .into_iter()
            .flat_map(|c| &c.routes)
            .map(|r| (r.config.id, r))
            .collect();
        let mut routes = self
            .clone()
            .with_builtin_path_defaults()
            .routes
            .into_iter()
            .map(|mut route| {
                route.prefix = normalize_route_prefix(&route.prefix);
                if let Some(&compiled) = previous.get(&route.id)
                    && compiled.config == route
                {
                    return compiled.clone();
                }
                let cache_policy =
                    resolve_cache_policy_for_route(base.clone(), reported, cache, &route);
                let features = route.features.apply(config.route_features.defaults);
                let injections = ResolvedInjections::resolve_route(
                    config.compat_profile,
                    &config.prompt_injection,
                    &route.prefix,
                    &route.prompt_injection,
                );
                CompiledRoute {
                    config: route,
                    cache_policy,
                    features,
                    injections,
                }
            })
            .collect::<Vec<_>>();
        routes.sort_by_key(|route| std::cmp::Reverse(route.config.prefix.len()));
        CompiledRoutes {
            routes,
            generation: config.storage_revision.and_then(|v| v.try_into().ok()),
        }
    }
    #[cfg(test)]
    pub fn route_mut(&mut self, prefix: &str) -> &mut RouteConfig {
        let prefix = normalize_route_prefix(prefix);
        let index = self
            .routes
            .iter()
            .position(|r| normalize_route_prefix(&r.prefix) == prefix)
            .unwrap_or_else(|| {
                self.routes.push(RouteConfig::new(&prefix));
                self.routes.len() - 1
            });
        &mut self.routes[index]
    }
    pub fn match_endpoint(&self, endpoint: &str) -> Option<&RouteConfig> {
        self.routes
            .iter()
            .filter(|route| prefix_matches(&normalize_route_prefix(&route.prefix), endpoint))
            .max_by_key(|route| normalize_route_prefix(&route.prefix).len())
    }
}
#[derive(Clone, Debug)]
pub struct CompiledRoute {
    pub config: RouteConfig,
    pub cache_policy: ResolvedCacheRoutePolicy,
    pub features: RouteFeatureSet,
    pub injections: ResolvedInjections,
}
impl CompiledRoute {
    /// 路由绑定的平台。
    pub fn platform(&self) -> Platform {
        self.config.platform
    }

    pub fn enabled_for_platform(&self, platform: Platform) -> bool {
        self.config.enabled_for_platform(platform)
    }

    /// 路由 → 平台 → 策略：这条路由的某个平台入口实际挂的缓存策略；入口没开时为 `None`。
    pub fn cache_strategy_for_platform(
        &self,
        platform: Platform,
    ) -> Option<PromptCacheStrategyType> {
        self.enabled_for_platform(platform)
            .then_some(self.cache_policy.policy.cache_type)
    }
}

#[derive(Clone, Debug, Default)]
pub struct CompiledRoutes {
    pub(crate) generation: Option<u64>,
    pub routes: Vec<CompiledRoute>,
}
impl CompiledRoutes {
    pub fn match_endpoint(&self, endpoint: &str) -> Option<&CompiledRoute> {
        self.routes
            .iter()
            .find(|route| prefix_matches(&route.config.prefix, endpoint))
    }
    /// 匹配不到时退回内置的默认路由（校验保证它存在）。请求进入处理前已经按路由校验过，这里只是
    /// 给取策略的调用方兜底，避免在路径不属于任何路由时取不到策略。
    pub fn match_endpoint_or_default(&self, endpoint: &str) -> Option<&CompiledRoute> {
        self.match_endpoint(endpoint).or_else(|| {
            self.routes
                .iter()
                .find(|route| route.config.prefix == DEFAULT_ROUTE_PREFIX)
        })
    }
    pub fn endpoint_enabled(&self, endpoint: &str) -> bool {
        self.endpoint_enabled_for_platform(Platform::Claude, endpoint)
    }

    pub fn endpoint_enabled_for_platform(&self, platform: Platform, endpoint: &str) -> bool {
        let Some(route) = self.match_endpoint(endpoint) else {
            return false;
        };
        let Some(relative) = endpoint.strip_prefix(&route.config.prefix) else {
            return false;
        };
        let after_version = relative
            .strip_prefix("/v1beta")
            .filter(|_| platform == Platform::Gemini)
            .or_else(|| relative.strip_prefix("/v1"))
            .filter(|rest| rest.is_empty() || rest.starts_with('/'));
        let Some(after_version) = after_version else {
            return false;
        };
        // 版本段后面紧跟的又是保留名（/claude/v1/v1/messages）：那是把保留名当路由名用的地址，
        // 不是任何路由的接口。
        let first_segment = after_version
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("");
        !RESERVED_ROUTE_NAMES.contains(&first_segment) && route.enabled_for_platform(platform)
    }
}

// ─── 更早的配置形态（pathOverrides / definedCacheRoutes / accountRouteRules）转成路由 ───
//
// 这些字段的键是没有平台前缀的路径片段（""、/v1、/cc、/cc/v1、/dfcache、/dfcache/{name}），语义是“按路径前缀
// 继承”。转换在这套路径片段里按原语义算出每条路由的设置，最后把路由键写成现在的形式（都是 Claude 路由）：
// `""` → `/claude`，`/cc` → `/claude/cc`，`/dfcache/{name}` → `/claude/{name}`。

const LEGACY_BUILTIN_PREFIXES: [&str; 4] = ["", "/cc", "/ha", "/na"];
const LEGACY_CUSTOM_PREFIX: &str = "/dfcache/";

fn legacy_normalize_route_prefix(prefix: &str) -> String {
    let prefix = normalize_route_prefix(prefix);
    // 根入口的覆盖写成 /v1。
    if prefix == "/v1" {
        String::new()
    } else {
        prefix
    }
}

/// 路径片段是不是一个可访问的入口：内置前缀或 `/dfcache/{name}`。
fn legacy_route_prefix(prefix: &str) -> Option<String> {
    let normalized = legacy_normalize_route_prefix(prefix);
    if LEGACY_BUILTIN_PREFIXES.contains(&normalized.as_str()) {
        return Some(normalized);
    }
    super::normalize_defined_cache_route(&normalized)
}

fn legacy_prefix_matches(prefix: &str, endpoint: &str) -> bool {
    prefix.is_empty()
        || endpoint == prefix
        || endpoint
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// 路径片段形式的入口 → 现在的路由键。
fn route_prefix_from_legacy(prefix: &str) -> String {
    let namespace = platform_route_namespace(Platform::default());
    match prefix.strip_prefix(LEGACY_CUSTOM_PREFIX) {
        Some(name) => format!("{namespace}/{name}"),
        None => format!("{namespace}{prefix}"),
    }
}

/// 现在的 Claude 路由键 → 路径片段形式；其它平台的路由在那套路径里没有对应，返回 `None`。
fn legacy_prefix_for_route(prefix: &str) -> Option<String> {
    let namespace = platform_route_namespace(Platform::default());
    let normalized = normalize_route_prefix(prefix);
    if is_builtin_route_prefix(&normalized) {
        return Some(normalized[namespace.len()..].to_string());
    }
    let name = normalized
        .strip_prefix(namespace.as_str())?
        .strip_prefix('/')?;
    Some(format!("{LEGACY_CUSTOM_PREFIX}{name}"))
}

/// 更早部署里的账号路由规则写的是没有平台前缀的路径片段，按路径前缀匹配；现在的规则是路由键。
/// 恰好指向一个入口的片段换成对应的路由键（`/v1` → `/claude`，`/cc`、`/cc/v1` → `/claude/cc`，
/// `/dfcache/{name}` → `/claude/{name}`），`*` 与匹配全部入口的 `/` 换成 `*`，已经带平台的原样返回；
/// 其余（例如覆盖多个入口的 `/dfcache`）没有等价的写法，返回 `None`。
pub fn route_rule_from_legacy(rule: &str) -> Option<String> {
    let rule = super::normalize_route_rule(rule)?;
    if rule == "*" || rule == "/" {
        return Some("*".to_string());
    }
    if platform_for_route_prefix(&rule).is_some() {
        return Some(rule);
    }
    let entry = rule.strip_suffix("/v1").unwrap_or(&rule);
    legacy_route_prefix(entry).map(|prefix| route_prefix_from_legacy(&prefix))
}

pub fn migrate_path_overrides_to_routes(value: &mut Value) -> bool {
    let keys = [
        ("cachePolicy", "cachePolicy"),
        ("reportedUsage", "reportedUsage"),
        ("promptInjection", "promptInjection"),
        ("routeFeatures", "features"),
    ];
    let legacy = value.get("definedCacheRoutes").is_some()
        || keys.iter().any(|(key, _)| {
            value
                .get(*key)
                .and_then(|v| v.get("pathOverrides"))
                .is_some()
        })
        || value.pointer("/accounts/accountRouteMode").is_some()
        || value.pointer("/accounts/accountRouteRules").is_some();
    if !legacy {
        return false;
    }
    // 下面的 routes 以路径片段形式的入口为键，最后统一换成现在的路由键。
    let builtin = serde_json::to_value(RoutesConfig::default()).expect("serialize builtin routes");
    let mut routes = builtin
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|route| {
            let prefix = legacy_prefix_for_route(route["prefix"].as_str()?)?;
            Some((prefix, route.clone()))
        })
        .collect::<BTreeMap<String, Value>>();
    // 已有的 routes：现在写法的 Claude 路由换成路径片段参与合并，其它平台的路由原样带过去。
    let mut other_platform_routes = Vec::new();
    if let Some(existing) = value.get("routes").and_then(Value::as_array) {
        for route in existing {
            let raw = route.get("prefix").and_then(Value::as_str).unwrap_or("");
            let prefix = if platform_for_route_prefix(raw).is_some() {
                match legacy_prefix_for_route(raw) {
                    Some(prefix) => prefix,
                    None => {
                        other_platform_routes.push(route.clone());
                        continue;
                    }
                }
            } else {
                legacy_normalize_route_prefix(raw)
            };
            routes.insert(prefix, route.clone());
        }
    }
    let legacy_reported = value
        .pointer("/reportedUsage/pathOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let legacy_features = value
        .pointer("/routeFeatures/pathOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let legacy_injections = value
        .pointer("/promptInjection/pathOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    // 旧缓存覆盖表的全部键（含 /dfcache、/cc/v1 这类不是入口的片段）都保留为最长前缀匹配的
    // 来源：它们在旧系统里就是"按路径前缀继承"的语义，新路由仍按同样方式继承。
    let legacy_cache_overrides = value
        .pointer("/cachePolicy/pathOverrides")
        .and_then(Value::as_object)
        .map(|overrides| {
            overrides
                .iter()
                .filter(|(_, policy)| policy.as_object().is_some_and(|fields| !fields.is_empty()))
                .map(|(prefix, policy)| (legacy_normalize_route_prefix(prefix), policy.clone()))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    for (key, target) in keys {
        if let Some(overrides) = value
            .get_mut(key)
            .and_then(Value::as_object_mut)
            .and_then(|v| v.remove("pathOverrides"))
            .and_then(|v| v.as_object().cloned())
        {
            for (prefix, policy) in overrides {
                // 旧表的键可以是任意路径片段（/cc/v1、/dfcache、/new ...）。只有内置前缀和
                // /dfcache/{name} 才是可访问入口；其余键只作为下方最长前缀匹配的来源，不生成路由。
                let Some(prefix) = legacy_route_prefix(&prefix) else {
                    continue;
                };
                let route = routes
                    .entry(prefix.clone())
                    .or_insert_with(|| json!({"prefix": prefix, "name": prefix, "enabled": true}));
                route[target] = policy;
            }
        }
    }
    if let Some(defined) = value
        .as_object_mut()
        .and_then(|v| v.remove("definedCacheRoutes"))
        .and_then(|v| v.as_array().cloned())
    {
        for name in defined.iter().filter_map(Value::as_str) {
            let candidate = if name.trim().starts_with(LEGACY_CUSTOM_PREFIX) {
                name.trim().to_string()
            } else {
                format!("{LEGACY_CUSTOM_PREFIX}{}", name.trim().trim_matches('/'))
            };
            if let Some(prefix) = super::normalize_defined_cache_route(&candidate) {
                let route = routes
                    .entry(prefix.clone())
                    .or_insert_with(|| json!({"prefix": prefix, "name": prefix, "enabled": true}));
                if route.get("cachePolicy").is_none() {
                    route["cachePolicy"] =
                        json!({"cacheType":"current_high_cache", "routeNamespace":true});
                }
            }
        }
    }
    let mut legacy_cache = legacy_cache_overrides;
    for (prefix, route) in &routes {
        if let Some(policy) = route
            .get("cachePolicy")
            .filter(|policy| policy.is_object() && !policy.as_object().unwrap().is_empty())
        {
            legacy_cache.insert(prefix.clone(), policy.clone());
        }
    }
    for (prefix, route) in &mut routes {
        let endpoint = if prefix.ends_with("/v1") {
            format!("{prefix}/messages")
        } else {
            format!("{prefix}/v1/messages")
        };
        if route.get("cachePolicy").is_none() {
            let policy = legacy_cache
                .iter()
                .filter(|(candidate, _)| {
                    // 旧根缓存覆盖只匹配 /v1，不能继承到任意新入口。
                    let candidate = if candidate.is_empty() {
                        "/v1"
                    } else {
                        candidate.as_str()
                    };
                    legacy_prefix_matches(candidate, &endpoint)
                })
                .max_by_key(|(candidate, _)| candidate.len())
                .map(|(_, policy)| policy.clone())
                .unwrap_or_else(|| json!({"cacheType":"no_cache"}));
            route["cachePolicy"] = policy;
        }
        if let Some((_, policy)) = legacy_reported
            .iter()
            .filter(|(candidate, _)| {
                legacy_prefix_matches(&legacy_normalize_route_prefix(candidate), &endpoint)
            })
            .max_by_key(|(candidate, _)| legacy_normalize_route_prefix(candidate).len())
        {
            route["reportedUsage"] = policy.clone();
        }
        for (source, target) in [
            (&legacy_features, "features"),
            (&legacy_injections, "promptInjection"),
        ] {
            let mut matching = source
                .iter()
                .filter(|(candidate, _)| {
                    legacy_prefix_matches(&legacy_normalize_route_prefix(candidate), &endpoint)
                })
                .collect::<Vec<_>>();
            matching.sort_by_key(|(candidate, _)| legacy_normalize_route_prefix(candidate).len());
            let mut merged = serde_json::Map::new();
            for (_, patch) in matching {
                if let Some(fields) = patch.as_object() {
                    for (key, value) in fields {
                        if target == "promptInjection" {
                            if let Some(item) = value.as_object() {
                                merged
                                    .entry(key.clone())
                                    .or_insert_with(|| json!({}))
                                    .as_object_mut()
                                    .unwrap()
                                    .extend(
                                        item.iter()
                                            .filter(|(_, value)| !value.is_null())
                                            .map(|(key, value)| (key.clone(), value.clone())),
                                    );
                            }
                        } else {
                            merged.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            if !merged.is_empty() {
                route[target] = Value::Object(merged);
            }
        }
    }
    let external = value.get_mut("accounts").and_then(Value::as_object_mut);
    if let Some(external) = external {
        let mode = external
            .remove("accountRouteMode")
            .and_then(|v| serde_json::from_value::<RouteRuleMode>(v).ok())
            .unwrap_or_default();
        let rules = external
            .remove("accountRouteRules")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
            .unwrap_or_default();
        for (prefix, route) in &mut routes {
            let endpoint = if prefix.ends_with("/v1") {
                format!("{prefix}/messages")
            } else {
                format!("{prefix}/v1/messages")
            };
            if !legacy_route_policy_allows(mode, &rules, &endpoint) {
                route["accountRule"] = json!({"mode":"deny_list", "rules":["*"]});
                tracing::warn!(route = prefix, "迁移的路由账号规则拒绝全部账号");
            }
        }
    }
    let mut migrated = routes
        .into_iter()
        .map(|(legacy, mut route)| {
            let prefix = route_prefix_from_legacy(&legacy);
            // 没有名称、或者名称只是照抄了路径片段的，改用现在的路由键。
            let name = route
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if name.is_empty() || legacy_normalize_route_prefix(name) == legacy {
                route["name"] = json!(prefix);
            }
            route["prefix"] = json!(prefix);
            route
        })
        .collect::<Vec<_>>();
    migrated.extend(other_platform_routes);
    value["routes"] = Value::Array(migrated);
    value["runtimeConfigMigrationVersion"] = json!(2);
    true
}

/// 旧的全局账号路由规则（`accounts.accountRouteRules`）按路径前缀匹配。
fn legacy_route_policy_allows(mode: RouteRuleMode, rules: &[String], endpoint: &str) -> bool {
    let matches = |rule: &String| {
        let Some(rule) = super::normalize_route_rule(rule) else {
            return false;
        };
        if rule == "*" {
            return true;
        }
        let endpoint = endpoint.trim().to_ascii_lowercase();
        endpoint == rule
            || endpoint
                .strip_prefix(&rule)
                .is_some_and(|rest| rule.ends_with('/') || rest.starts_with('/'))
    };
    match mode {
        RouteRuleMode::AllowAll => true,
        RouteRuleMode::AllowList => rules.iter().any(matches),
        RouteRuleMode::DenyList => !rules.iter().any(matches),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{AccountsConfig, CapacityMode, route_policy_allows};
    use super::*;
    use crate::accounts::AccountOverrides;

    #[test]
    fn prefixes_and_longest_match() {
        for (raw, expected) in [
            ("", ""),
            (" / ", ""),
            (" claude/cc/// ", "/claude/cc"),
            ("/claude/foo/", "/claude/foo"),
            ("custom", "/custom"),
        ] {
            assert_eq!(normalize_route_prefix(raw), expected);
        }
        let mut routes = RoutesConfig::default();
        routes.route_mut("/claude/team");
        routes.route_mut("/claude/foo");
        let compiled = routes.compile();
        for (endpoint, prefix) in [
            ("/claude/v1/messages", "/claude"),
            ("/claude/cc/v1/messages", "/claude/cc"),
            ("/claude/cc/team/v1/messages", "/claude/cc"),
            ("/claude/cc/teams", "/claude/cc"),
            ("/claude/team/v1/messages", "/claude/team"),
            ("/claude/foo/v1/messages", "/claude/foo"),
            // 没有配的路由名落在默认路由的路径空间里，但不是它的接口（见下面的 endpoint_enabled）。
            ("/claude/foobar/v1/messages", "/claude"),
        ] {
            assert_eq!(
                compiled.match_endpoint(endpoint).unwrap().config.prefix,
                prefix
            );
        }
        // 不在任何平台命名空间里的路径不属于任何路由；取策略的调用方用默认路由兜底。
        for endpoint in [
            "",
            "/v1/messages",
            "/cc/v1/messages",
            "/dfcache/team/v1/messages",
            "/unknown",
            "/claudex/v1/messages",
        ] {
            assert!(compiled.match_endpoint(endpoint).is_none(), "{endpoint}");
            assert_eq!(
                compiled
                    .match_endpoint_or_default(endpoint)
                    .unwrap()
                    .config
                    .prefix,
                DEFAULT_ROUTE_PREFIX
            );
            assert!(!compiled.endpoint_enabled(endpoint), "{endpoint}");
        }
        assert!(compiled.endpoint_enabled("/claude/v1/messages"));
        assert!(compiled.endpoint_enabled("/claude/foo/v1/messages"));
        assert!(!compiled.endpoint_enabled("/claude/missing/v1/messages"));
        assert!(!compiled.endpoint_enabled("/claude/foobar/v1/messages"));
        // 保留名不是路由名：/claude/v1/v1/messages 不是名为 v1 的路由的接口。
        assert!(!compiled.endpoint_enabled("/claude/v1/v1/messages"));
        assert!(!compiled.endpoint_enabled("/claude/api/v1/messages"));
        assert!(!compiled.endpoint_enabled("/claude/v1beta/v1/messages"));
        routes.route_mut("/claude/foo").enabled = false;
        assert!(!routes.compile().endpoint_enabled("/claude/foo/v1/messages"));
    }

    #[test]
    fn duplicate_prefixes_and_builtin_removal_are_rejected() {
        for builtin in BUILTIN_ROUTE_PREFIXES {
            let mut routes = RoutesConfig::default();
            routes.routes.retain(|route| route.prefix != builtin);
            assert!(routes.validate().is_err(), "{builtin}");
            assert!(routes.with_builtin_path_defaults().validate().is_ok());
        }
        for duplicate in [
            " claude/cc/ ",
            "/claude/cc",
            "/claude/CC",
            "/claude",
            "/claude/",
        ] {
            let mut routes = RoutesConfig::default();
            routes.routes.push(RouteConfig::new(duplicate));
            assert!(
                routes.validate().unwrap_err().contains("重复路由前缀"),
                "{duplicate}"
            );
        }
    }

    #[test]
    fn route_ids_and_retry_limits_reject_out_of_range_inputs() {
        let mut routes = Config::default().routes;
        for invalid in [0, 11, u32::MAX] {
            routes.routes[0].retry_max_attempts = Some(invalid);
            assert!(routes.validate().unwrap_err().contains("retryMaxAttempts"));
        }
        routes.routes[0].retry_max_attempts = Some(1);
        routes.routes[0].id = u64::MAX;
        routes.routes[1].id = 0;
        assert!(routes.assign_route_ids().validate().is_err());
    }

    #[test]
    fn route_ids_are_assigned_once_and_kept_stable() {
        let routes = RoutesConfig::default();
        let ids = routes.routes.iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids, vec![1, 2, 3, 4], "内置四条按顺序拿到 1..4");
        let mut routes = routes;
        routes.routes.push(RouteConfig::new("/claude/team"));
        let routes = routes.assign_route_ids();
        assert_eq!(routes.route_by_id(5).unwrap().prefix, "/claude/team");
        // 删掉中间一条再补，不复用旧 id
        let mut routes = routes;
        routes.routes.retain(|r| r.id != 2);
        routes.routes.push(RouteConfig::new("/claude/other"));
        let routes = routes.assign_route_ids();
        assert_eq!(routes.route_by_id(6).unwrap().prefix, "/claude/other");
        assert!(routes.route_by_id(2).is_none());
        // 旧 JSON 没有 id 字段也能解析并补齐
        let parsed: RoutesConfig =
            serde_json::from_str(r#"[{"prefix":"/claude/cc"},{"prefix":"/claude/x"}]"#).unwrap();
        let parsed = parsed.with_builtin_path_defaults();
        assert!(parsed.routes.iter().all(|r| r.id > 0));
        let mut dup = RoutesConfig::default();
        dup.routes[1].id = dup.routes[0].id;
        assert!(dup.validate().is_err());
    }

    /// 路由键必须以平台开头：`/{平台}` 或 `/{平台}/{name}`。不带平台的旧写法、保留名、多段路由名都拒绝。
    #[test]
    fn route_prefixes_must_start_with_a_platform() {
        for (raw, expected) in [
            ("/claude", Some("/claude")),
            (" claude/ ", Some("/claude")),
            ("/claude/cc", Some("/claude/cc")),
            ("/claude/team-a", Some("/claude/team-a")),
            (" claude/Team.B_1/ ", Some("/claude/team.b_1")),
            ("/gemini", Some("/gemini")),
            ("/gemini/cc", Some("/gemini/cc")),
            ("/gemini/Team", Some("/gemini/team")),
            // 不带平台的旧写法
            ("", None),
            ("/", None),
            ("v1", None),
            ("/cc", None),
            ("/team", None),
            ("/dfcache/team", None),
            ("/api", None),
            ("/ui", None),
            // 保留名：默认路由下接口路径的第一段
            ("/claude/v1", None),
            ("/claude/V1", None),
            ("/claude/v1beta", None),
            ("/claude/api", None),
            ("/gemini/v1", None),
            ("/gemini/v1beta", None),
            ("/gemini/api", None),
            // 多段、非法字符、只是长得像平台的第一段
            ("/claude/a/b", None),
            ("/claude/has space", None),
            ("/claude/..", None),
            ("/claudex/a", None),
            ("/Claude/a", None),
            ("/openai/a", None),
        ] {
            assert_eq!(
                validate_route_prefix(raw).ok().as_deref(),
                expected,
                "{raw:?}"
            );
        }
        for (prefix, platform) in [
            ("/claude", Some(Platform::Claude)),
            ("/claude/cc/v1/messages", Some(Platform::Claude)),
            ("/gemini", Some(Platform::Gemini)),
            ("/gemini/team/v1beta/models", Some(Platform::Gemini)),
            ("", None),
            ("/v1/messages", None),
            ("/cc", None),
            ("/geminix", None),
        ] {
            assert_eq!(platform_for_route_prefix(prefix), platform, "{prefix:?}");
        }
        // 旧写法的报错要指向迁移文档，而不是只说“不合法”。
        for legacy in ["", "/cc", "/dfcache/team"] {
            let mut routes = RoutesConfig::default();
            routes.routes.push(RouteConfig::new(legacy));
            let error = routes.validate().unwrap_err();
            assert!(error.contains("第 10 节"), "{legacy:?}: {error}");
        }
        let mut routes = RoutesConfig::default();
        routes.routes.push(RouteConfig::new("/claude/team"));
        assert!(routes.validate().is_ok());
        // 平台由前缀决定：前缀在 /claude 下的路由不能标成别的平台。
        let mut routes = RoutesConfig::default();
        let mut route = RouteConfig::new("/claude/team");
        assert_eq!(route.platform, Platform::Claude);
        route.platform = Platform::Gemini;
        routes.routes.push(route);
        assert!(
            routes
                .validate()
                .unwrap_err()
                .contains("前缀必须是 /gemini")
        );
        assert_eq!(RouteConfig::new("/gemini/team").platform, Platform::Gemini);
    }

    /// 读入配置时平台按前缀设置；写了 platform 但与前缀不一致时报错，不会悄悄改掉。
    #[test]
    fn deserialize_sets_platform_from_prefix_and_rejects_mismatch() {
        let routes: RoutesConfig = serde_json::from_value(json!([
            {"prefix": "/claude/team"},
            {"prefix": "/gemini"},
            {"prefix": "/gemini/team", "platform": "gemini"}
        ]))
        .unwrap();
        let platforms = routes
            .routes
            .iter()
            .map(|route| route.platform)
            .collect::<Vec<_>>();
        assert_eq!(
            platforms,
            vec![Platform::Claude, Platform::Gemini, Platform::Gemini]
        );
        // 写出时 Claude 路由不带 platform，Gemini 路由带。
        let written = serde_json::to_value(&routes).unwrap();
        assert!(written[0].get("platform").is_none());
        assert_eq!(written[1]["platform"], "gemini");
        for mismatch in [
            json!([{"prefix": "/claude/team", "platform": "gemini"}]),
            json!([{"prefix": "/gemini/team", "platform": "claude"}]),
        ] {
            let error = serde_json::from_value::<RoutesConfig>(mismatch)
                .unwrap_err()
                .to_string();
            assert!(error.contains("platform 不能写成"), "{error}");
        }
    }

    #[test]
    fn bidirectional_rules_table() {
        let cases = [
            (RouteRuleMode::AllowAll, Vec::<String>::new(), true),
            (RouteRuleMode::AllowList, vec![], false),
            (RouteRuleMode::AllowList, vec!["*".into()], true),
            (RouteRuleMode::AllowList, vec!["7".into()], true),
            (RouteRuleMode::AllowList, vec!["8".into()], false),
            (RouteRuleMode::DenyList, vec![], true),
            (RouteRuleMode::DenyList, vec!["*".into()], false),
            (RouteRuleMode::DenyList, vec!["7".into()], false),
            (RouteRuleMode::DenyList, vec!["8".into()], true),
        ];
        for (mode, rules, expected) in &cases {
            for (account_mode, account_rules, account_expected) in &cases {
                let account_rules = account_rules
                    .iter()
                    .map(|rule| match rule.as_str() {
                        "7" => "/claude/cc".into(),
                        "8" => "/claude/ha".into(),
                        _ => rule.clone(),
                    })
                    .collect::<Vec<_>>();
                let route = RouteRule {
                    mode: *mode,
                    rules: rules.clone(),
                };
                let actual = route.allows_account(7)
                    && route_policy_allows(*account_mode, &account_rules, "/Claude/CC/v1/messages");
                assert_eq!(
                    actual,
                    *expected && *account_expected,
                    "{mode:?} {rules:?} × {account_mode:?} {account_rules:?}"
                );
            }
        }
    }

    #[test]
    fn model_rules_match_exact_names_and_trailing_wildcards() {
        for (pattern, model, matches) in [
            ("claude-opus-*", "claude-opus-4-6-thinking[1m]", true),
            ("claude-opus-*", " Claude-Opus-5 ", true),
            // 前缀按请求里的原名比，不会先去掉 `anthropic/` 这类前缀。
            ("claude-opus-*", "anthropic/claude-opus-4-6", false),
            ("claude-opus-*", "claude-sonnet-4-5", false),
            ("claude-sonnet-4-5", "claude-sonnet-4-5", true),
            ("claude-sonnet-4-5", "claude-sonnet-4.5", false),
            ("claude-sonnet-4-5", "claude-sonnet-4-5-20250929", false),
            ("claude-sonnet-4-5", "claude-sonnet-4-5-thinking", false),
            ("claude-sonnet-4-5", "sonnet", false),
            (
                "claude-sonnet-4-5-thinking",
                "claude-sonnet-4.5-thinking",
                false,
            ),
            ("claude-sonnet-4-5", "claude-opus-4-6", false),
            ("*", "arbitrary-model", true),
        ] {
            for mode in [
                RouteRuleMode::AllowAll,
                RouteRuleMode::AllowList,
                RouteRuleMode::DenyList,
            ] {
                let rule = RouteRule {
                    mode,
                    rules: vec![pattern.into()],
                };
                assert_eq!(
                    rule.allows_model(model),
                    match mode {
                        RouteRuleMode::AllowAll => true,
                        RouteRuleMode::AllowList => matches,
                        RouteRuleMode::DenyList => !matches,
                    },
                    "{mode:?} {pattern} {model}"
                );
            }
        }
    }

    #[test]
    fn account_overrides_inherit_and_override_every_field() {
        let global = AccountsConfig::default();
        let inherited = AccountOverrides::default().merge(&global);
        let global_json = serde_json::to_value(&global).unwrap();
        assert_eq!(serde_json::to_value(inherited).unwrap(), global_json);
        for (account_field, global_field, value) in [
            ("requestTimeoutSecs", "requestTimeoutSecs", json!(123)),
            (
                "streamRequestTimeoutSecs",
                "streamRequestTimeoutSecs",
                json!(234),
            ),
            ("streamIdleTimeoutSecs", "streamIdleTimeoutSecs", json!(45)),
            (
                "streamFirstOutputTimeoutSecs",
                "streamFirstOutputTimeoutSecs",
                json!(67),
            ),
            (
                "usageProjectionUpliftPercent",
                "usageProjectionUpliftPercent",
                json!(17),
            ),
            (
                "usageProjectionCostFloorEnabled",
                "usageProjectionCostFloorEnabled",
                json!(!global.usage_projection_cost_floor_enabled),
            ),
            (
                "usageProjectionCostFloorMarginPercent",
                "usageProjectionCostFloorMarginPercent",
                json!(19),
            ),
            (
                "usageProjectionOutputUpliftMinTokens",
                "usageProjectionOutputUpliftMinTokens",
                json!(345),
            ),
            (
                "usageProjectionOutputUpliftPercent",
                "usageProjectionOutputUpliftPercent",
                json!(23),
            ),
        ] {
            let overrides: AccountOverrides =
                serde_json::from_value(json!({account_field: value})).unwrap();
            let effective = serde_json::to_value(overrides.merge(&global)).unwrap();
            let mut expected = global_json.clone();
            expected[global_field] = value;
            assert_eq!(effective, expected, "{account_field}");
        }
    }

    #[test]
    fn scheduler_defaults_table() {
        let defaults = serde_json::to_value(AccountsConfig::default()).unwrap();
        // 高并发默认值（04 章）：全局并发 1024、队列 256、首输出超时 45 秒。
        for (field, expected) in [
            ("dispatchMaxWaitSecs", json!(60)),
            ("maxQueuedRequests", json!(256)),
            ("globalMaxConcurrentRequests", json!(1024)),
            ("streamFirstOutputTimeoutSecs", json!(45)),
            ("capacityMode", json!("wait")),
            ("enabled", json!(true)),
        ] {
            assert_eq!(defaults[field], expected, "{field}");
        }
        assert_eq!(AccountsConfig::default().capacity_mode, CapacityMode::Wait);
    }

    #[test]
    fn migration_merges_union_dfcache_and_global_rules_idempotently() {
        let mut value = json!({
            "runtimeConfigMigrationVersion": 1,
            "cachePolicy": {"pathOverrides": {"/cc": {"cacheType":"current_high_cache"}, "cache": {"cacheType":"no_cache"}}},
            "reportedUsage": {"pathOverrides": {"/cc/": {"input":{"mode":"raw"}}, "/report": {}}},
            "promptInjection": {"pathOverrides": {"/cc": {"taskQuality":{"enabled":true}}, "/inject": {"custom":{"enabled":false}}}},
            "routeFeatures": {"pathOverrides": {"/cc": {"thinkingModelName":true}, "/feature": {"historySanitize":true}}},
            "definedCacheRoutes": ["foo", "/dfcache/bar/"],
            "accounts": {"accountRouteMode":"allow_list", "accountRouteRules":["/cc", "/dfcache/foo"]}
        });
        assert!(migrate_path_overrides_to_routes(&mut value));
        let config: Config = serde_json::from_value(value.clone()).unwrap();
        config.routes.validate().unwrap();
        // 旧表里的根级键（/cache、/report、/inject、/feature）不是合法入口，不能变成可访问路由：
        // 迁移后只有内置四条和两条 /dfcache/{name} 转成的路由，路由键都带平台。
        assert_eq!(
            config
                .routes
                .routes
                .iter()
                .map(|route| route.prefix.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "/claude",
                "/claude/cc",
                "/claude/ha",
                "/claude/na",
                "/claude/foo",
                "/claude/bar"
            ])
        );
        let cc = config
            .routes
            .match_endpoint("/claude/cc/v1/messages")
            .unwrap();
        assert!(cc.reported_usage.is_some());
        assert!(cc.cache_policy.cache_type.is_some());
        assert_eq!(cc.features.thinking_model_name, Some(true));
        assert_eq!(
            cc.prompt_injection[&InjectionId::TaskQuality].enabled,
            Some(true)
        );
        assert!(cc.account_rule.allows_account(1));
        assert!(
            !config
                .routes
                .match_endpoint("/claude/ha/v1/messages")
                .unwrap()
                .account_rule
                .allows_account(1)
        );
        // 旧规则写的 /dfcache/foo 放行的是现在的 /claude/foo，没写到的 /dfcache/bar 被拒绝。
        for (prefix, allowed) in [("/claude/foo", true), ("/claude/bar", false)] {
            let route = config
                .routes
                .routes
                .iter()
                .find(|route| route.prefix == prefix)
                .unwrap();
            assert_eq!(route.account_rule.allows_account(1), allowed, "{prefix}");
        }
        assert_eq!(value["runtimeConfigMigrationVersion"], 2);
        assert!(!migrate_path_overrides_to_routes(&mut value));
        assert_eq!(
            serde_json::from_value::<Config>(value).unwrap().routes,
            config.routes
        );
    }

    #[test]
    fn migration_preserves_cache_policy_when_other_tables_add_routes() {
        let config = Config::from_json_value(json!({
            "cachePolicy":{"pathOverrides":{"/dfcache":{"cacheType":"bounded_high_cache"}}},
            "routeFeatures":{"pathOverrides":{"/new":{"historySanitize":true}, "/dfcache/team":{"thinkingModelName":true}, "/cc/team":{"historySanitize":true}}}
        })).unwrap();
        // 旧表里的 /new、/cc/team 不是合法入口（不在 /dfcache 下），迁移时丢弃，不生成路由。
        assert_eq!(
            config
                .routes
                .routes
                .iter()
                .map(|route| route.prefix.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "/claude",
                "/claude/cc",
                "/claude/ha",
                "/claude/na",
                "/claude/team"
            ])
        );
        for (endpoint, expected) in [
            (
                "/claude/v1/messages",
                PromptCacheStrategyType::CurrentHighCache,
            ),
            (
                "/claude/team/v1/messages",
                PromptCacheStrategyType::BoundedHighCache,
            ),
            (
                "/claude/cc/team/v1/messages",
                PromptCacheStrategyType::CurrentHighCache,
            ),
        ] {
            assert_eq!(
                config.cache_policy_for_path(endpoint).policy.cache_type,
                expected,
                "{endpoint}"
            );
        }
    }

    #[test]
    fn migration_preserves_longest_reported_policy_for_each_route() {
        let mut value = json!({
            "cachePolicy": {"pathOverrides": {"/dfcache/team": {"cacheType":"current_high_cache"}}},
            "reportedUsage": {"pathOverrides": {
                "/dfcache": {"input":{"mode":"sample-max", "maxTokens":42}},
                "/dfcache/team/v1": {"input":{"mode":"sample-max", "maxTokens":17}}
            }},
            "definedCacheRoutes": ["team", "other"]
        });
        assert!(migrate_path_overrides_to_routes(&mut value));
        let routes: RoutesConfig = serde_json::from_value(value["routes"].clone()).unwrap();
        for (prefix, expected) in [("/claude/team", 17), ("/claude/other", 42)] {
            let route = routes
                .routes
                .iter()
                .find(|route| route.prefix == prefix)
                .unwrap();
            assert_eq!(
                serde_json::to_value(&route.reported_usage).unwrap()["input"]["maxTokens"],
                expected
            );
        }
    }

    #[test]
    fn migration_empty_and_each_legacy_key() {
        let mut empty = json!({});
        assert!(!migrate_path_overrides_to_routes(&mut empty));
        assert!(
            serde_json::from_value::<Config>(empty)
                .unwrap()
                .routes
                .validate()
                .is_ok()
        );
        for key in [
            "cachePolicy",
            "reportedUsage",
            "promptInjection",
            "routeFeatures",
        ] {
            let mut value = json!({key: {"pathOverrides": {}}});
            assert!(migrate_path_overrides_to_routes(&mut value));
            assert!(value[key].get("pathOverrides").is_none());
            assert_eq!(value["routes"].as_array().unwrap().len(), 4);
        }
    }

    /// 迁移写出的路由键一律带平台：根入口 → /claude，/cc → /claude/cc，/dfcache/{name} → /claude/{name}。
    /// 已经是新写法的路由（含其它平台的）原样保留；照抄路径片段的名称跟着换成新键，自己起的名称不动。
    #[test]
    fn migration_writes_platform_prefixed_route_keys() {
        let mut value = json!({
            "routes": [
                {"prefix": "/gemini", "name": "g", "platform": "gemini", "cachePolicy": {"cacheType": "no_cache"}},
                {"prefix": "/claude/keep", "name": "keep me", "cachePolicy": {"cacheType": "no_cache"}},
                {"prefix": "/dfcache/old", "name": "/dfcache/old", "cachePolicy": {"cacheType": "no_cache"}},
                {"prefix": "/ha", "name": "高缓存", "cachePolicy": {"cacheType": "current_high_cache"}}
            ],
            "definedCacheRoutes": ["team"],
            "routeFeatures": {"pathOverrides": {"/cc": {"historySanitize": true}}}
        });
        assert!(migrate_path_overrides_to_routes(&mut value));
        let names = value["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| {
                (
                    route["prefix"].as_str().unwrap().to_string(),
                    route["name"].as_str().unwrap().to_string(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            names,
            BTreeMap::from(
                [
                    ("/claude", "/claude"),
                    ("/claude/cc", "/claude/cc"),
                    ("/claude/ha", "高缓存"),
                    ("/claude/na", "/claude/na"),
                    ("/claude/keep", "keep me"),
                    ("/claude/old", "/claude/old"),
                    ("/claude/team", "/claude/team"),
                    ("/gemini", "g"),
                ]
                .map(|(prefix, name)| (prefix.to_string(), name.to_string()))
            )
        );
        let config = Config::from_json_value(value).unwrap();
        config.routes.validate().unwrap();
        let compiled = config.routes.compile_with_config(&config);
        assert!(
            compiled
                .match_endpoint("/claude/cc/v1/messages")
                .unwrap()
                .features
                .history_sanitize
        );
        assert_eq!(
            compiled
                .match_endpoint("/gemini/v1beta/models")
                .unwrap()
                .platform(),
            Platform::Gemini
        );
    }
}

#[cfg(test)]
mod legacy_fixture_tests {
    use super::*;

    #[test]
    fn migrate_redacted_deployed_config_shape() {
        let mut value = json!({
            "runtimeConfigMigrationVersion":1,
            "proxyUrl":"http://proxy.example.invalid:8080",
            "cachePolicy":{"currentHighCache":{"simulation":{"targetReadRatio":0.98,"tokenScale":1.6}},"pathOverrides":{
                "/v1":{"cacheType":"current_high_cache","routeNamespace":false},
                "/cc":{"cacheType":"current_high_cache","routeNamespace":false},
                "/dfcache/team-a":{"cacheType":"prefix_tool","routeNamespace":true}
            }},
            "reportedUsage":{"pathOverrides":{"/ha":{"input":{"mode":"sample-max","maxTokens":96}}}},
            "promptInjection":{"defaults":{"custom":{"enabled":false}},"texts":{"custom":"redacted deployment prompt"},"pathOverrides":{"/dfcache":{"custom":{"enabled":true}}}},
            "routeFeatures":{"pathOverrides":{"/dfcache":{"reasoningCompat":null,"historySanitize":true},"/dfcache/team-a":{"thinkingModelName":true}}},
            "definedCacheRoutes":["/dfcache/team-a","/dfcache/team-b"],
            "accounts":{"enabled":true,"accountRouteMode":"deny_list","accountRouteRules":["/na"],"dispatchMaxWaitSecs":60,"maxQueuedRequests":64,"capacityMode":"wait"}
        });
        assert!(migrate_path_overrides_to_routes(&mut value));
        let config = Config::from_json_value(value.clone()).unwrap();
        config.routes.validate_with_config(&config).unwrap();
        let compiled = config.routes.compile_with_config(&config);
        let team = compiled
            .match_endpoint("/claude/team-a/v1/messages")
            .unwrap();
        assert_eq!(
            team.cache_policy.policy.cache_type,
            PromptCacheStrategyType::PrefixTool
        );
        assert!(team.features.history_sanitize);
        assert!(team.features.thinking_model_name);
        assert!(team.injections.allows(InjectionId::Custom));
        assert!(
            compiled
                .match_endpoint("/claude/team-b/v1/messages")
                .unwrap()
                .features
                .history_sanitize
        );
        assert!(
            !compiled
                .match_endpoint("/claude/na/v1/messages")
                .unwrap()
                .config
                .account_rule
                .allows_account(1)
        );
        assert!(!migrate_path_overrides_to_routes(&mut value));
    }

    #[test]
    fn migration_keeps_builtin_defaults_when_only_features_are_overridden() {
        let config = Config::from_json_value(
            json!({"routeFeatures":{"pathOverrides":{"/cc":{"historySanitize":true}}}}),
        )
        .unwrap();
        let route = config
            .routes
            .compile()
            .match_endpoint("/claude/cc/v1/messages")
            .unwrap()
            .clone();
        assert_eq!(
            route.cache_policy.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(
            route.cache_policy.policy.reported_usage.input.max_tokens,
            96
        );
        assert!(route.features.history_sanitize);
    }
}

#[cfg(test)]
#[path = "routes_g2_tests.rs"]
mod g2_tests;

#[cfg(test)]
#[path = "routes_strategy_binding_tests.rs"]
mod strategy_binding_tests;
