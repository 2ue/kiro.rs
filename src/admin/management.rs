use super::*;
use crate::admin::middleware::AdminState;
use crate::config::routes::{RoutesConfig, normalize_route_prefix};
use axum::{
    Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn masked_proxy(proxy: Option<String>) -> Option<String> {
    proxy.map(|proxy| {
        let mut masked = proxy.clone();
        if let Ok(mut url) = url::Url::parse(&proxy) {
            if !url.username().is_empty() {
                let _ = url.set_username("***");
            }
            if url.password().is_some() {
                let _ = url.set_password(Some("***"));
            }
            masked = url.to_string();
        }
        masked
    })
}

pub(super) fn mask_account(mut account: Account) -> Account {
    account.proxy_url = masked_proxy(account.proxy_url);
    account
}

fn invalid(error: impl std::fmt::Display) -> AdminServiceError {
    AdminServiceError::InvalidCredential(error.to_string())
}
fn internal(error: impl std::fmt::Display) -> AdminServiceError {
    AdminServiceError::InternalError(error.to_string())
}
fn respond<T: Serialize>(result: Result<T, AdminServiceError>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => (error.status_code(), Json(error.into_response())).into_response(),
    }
}

pub(super) fn normalize_routes(
    mut routes: RoutesConfig,
    config: &Config,
) -> Result<RoutesConfig, AdminServiceError> {
    for route in &mut routes.routes {
        route.prefix = normalize_route_prefix(&route.prefix);
        route.name = route.name.trim().to_string();
        if route
            .prefix
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(invalid("路由前缀不能包含空白或控制字符"));
        }
        for rule in [&mut route.account_rule, &mut route.model_rule] {
            rule.rules = rule
                .rules
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
        }
        if route
            .model_rule
            .rules
            .iter()
            .any(|s| s.strip_suffix('*').unwrap_or(s).contains('*'))
        {
            return Err(invalid("模型通配符只允许出现在末尾"));
        }
        // 模型规则按路由绑定的平台规范化：Claude 保持原写法，其它平台归一成该平台的模型名。
        let platform = route.platform;
        if platform != crate::common::contracts::platform::Platform::Claude {
            let rule = &mut route.model_rule;
            rule.rules = rule
                .rules
                .iter()
                .map(|value| {
                    crate::models::catalog::normalize_model_id_for_platform(platform, value)
                })
                .filter(|value| !value.is_empty())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if rule.rules.iter().any(|value| {
                value
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
                    || value.contains('/')
            }) {
                return Err(invalid("模型规则必须使用有效模型名称"));
            }
        }
    }
    let routes = routes.assign_route_ids();
    routes
        .validate_with_config(config)
        .map_err(AdminServiceError::InvalidRequest)?;
    Ok(routes)
}

/// 删路由前检查请求 Key 的 `allowedRoutes`：被删前缀仍被任一 Key 引用时拒绝，并列出 Key 名称。
/// 两侧都按 `normalize_route_prefix` 比较，所以 policy 里写成 `/`、`/v1` 的根前缀也能对上。
pub(super) fn reject_removing_routes_referenced_by_keys(
    before: &RoutesConfig,
    after: &RoutesConfig,
    policies: &[RequestApiKeyPolicy],
) -> Result<(), AdminServiceError> {
    let remaining: BTreeSet<String> = after
        .routes
        .iter()
        .map(|route| normalize_route_prefix(&route.prefix))
        .collect();
    let removed: BTreeSet<String> = before
        .routes
        .iter()
        .map(|route| normalize_route_prefix(&route.prefix))
        .filter(|prefix| !remaining.contains(prefix))
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    let mut blocked: Vec<String> = Vec::new();
    for policy in policies {
        let referenced: Vec<String> = policy
            .allowed_routes
            .iter()
            .map(|prefix| normalize_route_prefix(prefix))
            .filter(|prefix| removed.contains(prefix))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if referenced.is_empty() {
            continue;
        }
        let label = if policy.name.trim().is_empty() {
            stable_request_api_key_id(&policy.api_key)
                .chars()
                .take(8)
                .collect::<String>()
        } else {
            policy.name.trim().to_string()
        };
        let display = referenced
            .iter()
            .map(|prefix| {
                if prefix.is_empty() {
                    "/".to_string()
                } else {
                    prefix.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        blocked.push(format!("{label}（{display}）"));
    }
    if blocked.is_empty() {
        return Ok(());
    }
    Err(AdminServiceError::InvalidRequest(format!(
        "以下请求 Key 的允许路由仍引用了要删除的路由，请先调整 Key：{}",
        blocked.join("；")
    )))
}

/// 对外地址 `/claude/{名字}` 里，内置路由名与接口路径的第一段（`cc`、`v1`、`api` 等）指的不是自定义路由，
/// 所以新建或改名的 Claude 自定义路由不能叫这些名字。保存前就有的同名路由不拦（否则旧配置没法再保存），
/// 它们没有对外地址，只能在过渡开关下用旧地址访问。
pub(super) fn reject_new_route_names_shadowed_in_public_addresses(
    before: &RoutesConfig,
    after: &RoutesConfig,
) -> Result<(), AdminServiceError> {
    use crate::config::routes::{public_route_prefix, route_name_shadowed_in_public_address};
    let existing: BTreeSet<String> = before
        .routes
        .iter()
        .map(|route| normalize_route_prefix(&route.prefix))
        .collect();
    for route in &after.routes {
        let prefix = normalize_route_prefix(&route.prefix);
        if route_name_shadowed_in_public_address(&prefix) && !existing.contains(&prefix) {
            return Err(AdminServiceError::InvalidRequest(format!(
                "路由名与已有地址 {} 冲突，请换一个名字",
                public_route_prefix(&prefix)
            )));
        }
    }
    Ok(())
}

fn cache_value(resolved: &crate::config::ResolvedCacheRoutePolicy) -> Value {
    let p = &resolved.policy;
    json!({"namespace": resolved.namespace, "policy": {
        "cacheType": p.cache_type, "simulation": p.simulation,
        "creationControl": p.creation_control, "reportedUsage": p.reported_usage,
        "bounds": p.bounds, "prefixTool": p.prefix_tool, "stableSegment": p.stable_segment,
        "hitShaping": p.hit_shaping, "coldRequestGuard": p.cold_request_guard,
        "prefixToolPlus": p.prefix_tool_plus, "cacheTtl": p.cache_ttl,
        "zeroUsageRepair": p.zero_usage_repair
    }})
}
fn leaf_sources(
    value: &Value,
    explicit: &Value,
    template: &Value,
    path: &str,
    sources: &mut BTreeMap<String, String>,
) {
    if let Some(fields) = value.as_object() {
        for (key, value) in fields {
            let path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            leaf_sources(value, &explicit[key], &template[key], &path, sources);
        }
    } else {
        sources.insert(
            path.to_string(),
            if !explicit.is_null() {
                "route"
            } else if !template.is_null() {
                "global_template"
            } else {
                "builtin_default"
            }
            .to_string(),
        );
    }
}
fn merge_source_template(target: &mut Value, fallback: &Value) {
    if let (Some(target), Some(fallback)) = (target.as_object_mut(), fallback.as_object()) {
        for (key, value) in fallback {
            if target.get(key).is_none_or(Value::is_null) {
                target.insert(key.clone(), value.clone());
            } else if let Some(current) = target.get_mut(key) {
                merge_source_template(current, value);
            }
        }
    }
}
fn ignored_route_parameters(
    platform: crate::common::contracts::platform::Platform,
) -> Vec<&'static str> {
    use crate::common::contracts::ingress::RouteFeatureId;
    let adapter = crate::platform::adapter(platform);
    let supported = adapter.route_features().supported();
    let mut ignored = [
        (
            RouteFeatureId::MissingMaxTokens,
            "features.missingMaxTokens",
        ),
        (RouteFeatureId::ReasoningCompat, "features.reasoningCompat"),
        (RouteFeatureId::HistorySanitize, "features.historySanitize"),
        (
            RouteFeatureId::ThinkingModelName,
            "features.thinkingModelName",
        ),
        (RouteFeatureId::ThinkingTrigger, "features.thinkingTrigger"),
        (RouteFeatureId::PayloadGuard, "features.payloadGuard"),
        (RouteFeatureId::PayloadShaping, "features.payloadShaping"),
        (RouteFeatureId::ImageProcessing, "features.imageProcessing"),
        (
            RouteFeatureId::ReturnRequestModel,
            "features.returnRequestModel",
        ),
        (RouteFeatureId::PromptInjection, "injections"),
    ]
    .into_iter()
    .filter_map(|(feature, field)| (!supported.contains(&feature)).then_some(field))
    .collect::<Vec<_>>();
    let capabilities = adapter.usage_capabilities();
    if !capabilities.has_cache_creation {
        ignored.extend([
            "reportedUsage.cacheCreation",
            "reportedUsage.finalCacheCreationMaxTokens",
            "reportedUsage.finalCacheCreationJitterMinTokens",
            "reportedUsage.finalCacheCreationJitterMaxTokens",
            "cachePolicy.creationControl",
            "cachePolicy.prefixToolPlus.creationFrequency",
            "cachePolicy.hitShaping.minCacheCreationTokens",
            "cachePolicy.hitShaping.minCreationRatio",
            "cachePolicy.prefixToolPlus.shaping.cacheCreation",
            "cachePolicy.prefixToolPlus.nonStream.profile.cacheCreation",
            "cachePolicy.prefixToolPlus.smallRequest.profile.cacheCreation",
            "cachePolicy.stableSegment.finalCacheCreationMaxTokens",
            "cachePolicy.stableSegment.finalCacheCreationJitterMinTokens",
            "cachePolicy.stableSegment.finalCacheCreationJitterMaxTokens",
        ]);
    }
    if !capabilities.has_cache_write_ttl_split {
        ignored.push("cacheTtl.account");
    }
    if !capabilities.requires_explicit_cache_marker {
        ignored.push("cachePolicy.stableSegment.honorExplicitCacheControl");
    }
    ignored
}

fn effective_route(config: &Config, prefix: &str) -> Result<Value, AdminServiceError> {
    let prefix = normalize_route_prefix(prefix);
    let compiled = config.routes.compile_with_config(config);
    let route = compiled
        .routes
        .iter()
        .find(|r| r.config.prefix == prefix)
        .ok_or_else(|| invalid(format!("路由不存在: {prefix}")))?;
    let cache = cache_value(&route.cache_policy);
    let templates = serde_json::to_value(&config.cache_policy).map_err(internal)?;
    let strategy = match route.cache_policy.policy.cache_type {
        crate::config::PromptCacheStrategyType::NoCache => "default",
        crate::config::PromptCacheStrategyType::CurrentHighCache => "currentHighCache",
        crate::config::PromptCacheStrategyType::PrefixTool => "prefixTool",
        crate::config::PromptCacheStrategyType::StableSegmentCache => "stableSegmentCache",
        crate::config::PromptCacheStrategyType::PrefixToolPlus => "prefixToolPlus",
        crate::config::PromptCacheStrategyType::BoundedHighCache => "boundedHighCache",
    };
    let mut explicit = serde_json::to_value(&route.config.cache_policy).map_err(internal)?;
    if explicit["reportedUsage"].is_null() {
        explicit["reportedUsage"] = json!(route.config.reported_usage);
    }
    let mut template = templates[strategy].clone();
    if !template.is_object() {
        template = json!({});
    }
    if strategy == "currentHighCache" {
        merge_source_template(&mut template, &templates["default"]);
    }
    fn global_differences(current: &Value, builtin: &Value) -> Value {
        if let Some(fields) = current.as_object() {
            Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.clone(), global_differences(value, &builtin[key])))
                    .collect(),
            )
        } else if current != builtin {
            current.clone()
        } else {
            Value::Null
        }
    }
    let global_base = cache_value(&crate::config::ResolvedCacheRoutePolicy {
        policy: config.legacy_cache_route_policy_default(),
        namespace: None,
    });
    let builtin_base = cache_value(&crate::config::ResolvedCacheRoutePolicy {
        policy: Config::default().legacy_cache_route_policy_default(),
        namespace: None,
    });
    merge_source_template(
        &mut template,
        &global_differences(&global_base["policy"], &builtin_base["policy"]),
    );
    let mut sources = BTreeMap::new();
    leaf_sources(
        &cache["policy"],
        &explicit,
        &template,
        "cachePolicy.policy",
        &mut sources,
    );
    sources.insert(
        "cachePolicy.namespace".into(),
        if route.config.cache_policy.route_namespace.is_some() {
            "route"
        } else {
            "builtin_default"
        }
        .into(),
    );
    let features = json!(route.features);
    let feature_overrides = json!(route.config.features);
    let global_features = json!(config.route_features.defaults);
    // null 是功能显式关闭，也属于路由层。
    for (name, value) in features.as_object().unwrap() {
        let layer = if feature_overrides.as_object().unwrap().contains_key(name)
            && (feature_overrides[name] != Value::Null
                || matches!(
                    name.as_str(),
                    "missingMaxTokens"
                        | "reasoningCompat"
                        | "payloadGuard"
                        | "payloadShaping"
                        | "imageProcessing"
                )) {
            "route"
        } else if global_features[name]
            != json!(crate::config::prompt_injection::RouteFeatureSet::default())[name]
        {
            "global_template"
        } else {
            "builtin_default"
        };
        let mut leaves = BTreeMap::new();
        leaf_sources(
            value,
            &Value::Null,
            &Value::Null,
            &format!("features.{name}"),
            &mut leaves,
        );
        for path in leaves.keys() {
            sources.insert(path.clone(), layer.into());
        }
    }
    let mut injection_items = serde_json::Map::new();
    for item in route.injections.items() {
        let name = serde_json::to_value(item.id)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        let layer = if route
            .config
            .prompt_injection
            .get(&item.id)
            .is_some_and(|o| o.enabled.is_some())
        {
            "route"
        } else if config.prompt_injection.defaults.contains_key(&item.id) {
            "global_template"
        } else {
            "builtin_default"
        };
        let value = json!({"allowed":item.allowed,"blocked":item.blocked});
        for field in ["allowed", "blocked"] {
            sources.insert(format!("injections.items.{name}.{field}"), layer.into());
        }
        injection_items.insert(name, value);
    }
    let mut injection_texts = serde_json::Map::new();
    for key in crate::config::prompt_injection::TextKey::ALL {
        let name = key.as_str();
        injection_texts.insert(name.into(), json!(route.injections.text(key)));
        let layer = if config.prompt_injection.texts.contains_key(&key) {
            "global_template"
        } else {
            "builtin_default"
        };
        sources.insert(format!("injections.texts.{name}"), layer.into());
    }
    for name in ["accountRule", "modelRule"] {
        for field in ["mode", "rules"] {
            sources.insert(format!("{name}.{field}"), "route".into());
        }
    }
    Ok(
        // publicPrefix：对外地址的前缀（平台开头），客户端的 base URL 用它；prefix 是内部的路由键。
        json!({"prefix": prefix, "publicPrefix": crate::config::routes::public_route_prefix(&prefix),
        "cachePolicy": cache, "features": features,
        "injections": {"items":injection_items,"texts":injection_texts}, "accountRule": route.config.account_rule,
        "modelRule": route.config.model_rule,
        // 路由 → 平台 → 策略：路由绑定的平台、该平台入口实际挂的策略（路由停用时为 null）、
        // 平台有没有缓存写，以及对这个平台不生效的路由参数。
        "platform": route.platform(),
        "cacheStrategy": route.cache_strategy_for_platform(route.platform()),
        "cacheWrite": crate::platform::adapter(route.platform()).usage_capabilities().has_cache_creation,
        "ignoredParameters": ignored_route_parameters(route.platform()),
        "sources": sources}),
    )
}

/// 平台 → 可选缓存策略的目录：新建 / 编辑路由时先定平台，再从该平台绑定的策略里选。
/// 绑定关系由策略注册表声明（`CacheStrategy::platforms`），这里只是按平台翻转后连同平台的缓存能力一起给出。
fn cache_strategy_catalog() -> Value {
    use crate::common::contracts::platform::Platform;
    let platforms = Platform::ALL
        .into_iter()
        .map(|platform| {
            let capabilities = crate::platform::adapter(platform).usage_capabilities();
            json!({
                "platform": platform,
                "defaultStrategy": crate::config::default_cache_strategy_for_platform(platform),
                "strategies": crate::config::platform_cache_strategies(platform),
                "capabilities": {
                    "cacheWrite": capabilities.has_cache_creation,
                    "cacheWriteTtlSplit": capabilities.has_cache_write_ttl_split,
                    "explicitCacheMarker": capabilities.requires_explicit_cache_marker,
                },
                "ignoredParameters": ignored_route_parameters(platform),
            })
        })
        .collect::<Vec<_>>();
    let strategies = crate::config::PromptCacheStrategyType::ALL
        .into_iter()
        .map(|strategy| {
            json!({
                "type": strategy,
                "platforms": crate::config::cache_strategy_platforms(strategy),
            })
        })
        .collect::<Vec<_>>();
    json!({"platforms": platforms, "strategies": strategies})
}

impl AdminService {
    pub fn get_routes(&self) -> RoutesConfig {
        self.runtime.config().routes
    }
    pub fn update_routes(&self, routes: RoutesConfig) -> Result<RoutesConfig, AdminServiceError> {
        let result = self.update_routes_inner(routes);
        if let Err(err) = &result {
            self.audit_failure("update_routes", "routes", None, err, json!({}));
        }
        result
    }
    fn update_routes_inner(&self, routes: RoutesConfig) -> Result<RoutesConfig, AdminServiceError> {
        let config = self.runtime.config();
        let routes = normalize_routes(routes, &config)?;
        reject_new_route_names_shadowed_in_public_addresses(&config.routes, &routes)?;
        reject_removing_routes_referenced_by_keys(
            &config.routes,
            &routes,
            &config.request_api_key_policies(),
        )?;
        self.runtime
            .update(|config| config.routes = routes.clone())
            .map_err(invalid)?;
        self.audit(
            "update_routes",
            "routes",
            None,
            true,
            None,
            json!({"prefixes": routes.routes.iter().map(|r| &r.prefix).collect::<Vec<_>>()}),
        );
        Ok(routes)
    }
    pub async fn account_effective(&self, id: u64) -> Result<Value, AdminServiceError> {
        let account = self
            .postgres_store
            .get_account(id, false)
            .await
            .map_err(internal)?
            .ok_or(AdminServiceError::NotFound { id })?;
        let config = self.runtime.config();
        let effective = account.overrides.merge(&config.accounts);
        let mut parameters = json!(effective);
        let mut sources: BTreeMap<String, String> = parameters
            .as_object()
            .unwrap()
            .keys()
            .map(|k| (k.clone(), "global".into()))
            .collect();
        for (key, value) in json!(account.overrides).as_object().unwrap() {
            if !value.is_null() {
                sources.insert(key.clone(), "account".into());
            }
        }
        if let Some(mode) = account.stream_response_mode {
            parameters["streamResponseMode"] = json!(mode);
            sources.insert("streamResponseMode".into(), "account".into());
        }
        if account.auto_disable_policy != crate::accounts::AutoDisablePolicy::Inherit {
            parameters["autoDisableEnabled"] =
                json!(account.auto_disable_policy == crate::accounts::AutoDisablePolicy::Enabled);
            sources.insert("autoDisableEnabled".into(), "account".into());
        }
        if account.pre_output_stream_retry_mode != crate::accounts::StreamRetryMode::Inherit {
            parameters["streamPreOutputRetryEnabled"] = json!(
                account.pre_output_stream_retry_mode != crate::accounts::StreamRetryMode::Disabled
            );
            sources.insert("streamPreOutputRetryEnabled".into(), "account".into());
        }
        for (key, value) in [
            ("priority", json!(account.priority)),
            (
                "maxConcurrentRequests",
                json!(account.max_concurrent_requests),
            ),
            ("costMultiplier", json!(account.cost_multiplier)),
            (
                "proxyUrl",
                json!(masked_proxy(
                    account.proxy_url.clone().or(config.proxy_url.clone())
                )),
            ),
        ] {
            parameters[key] = value;
            sources.insert(
                key.into(),
                if key == "proxyUrl" && account.proxy_url.is_none() {
                    "global"
                } else {
                    "account"
                }
                .into(),
            );
        }
        let retry_mode =
            if account.pre_output_stream_retry_mode == crate::accounts::StreamRetryMode::Inherit {
                if effective.stream_pre_output_retry_enabled {
                    crate::accounts::StreamRetryMode::Enabled
                } else {
                    crate::accounts::StreamRetryMode::Disabled
                }
            } else {
                account.pre_output_stream_retry_mode
            };
        let retry_mode = if retry_mode == crate::accounts::StreamRetryMode::EarlyCommit
            && !crate::platform::adapter(account.platform)
                .early_commit_protocol()
                .supported()
        {
            crate::accounts::StreamRetryMode::Enabled
        } else {
            retry_mode
        };
        parameters["preOutputStreamRetryMode"] = json!(retry_mode);
        sources.insert(
            "preOutputStreamRetryMode".into(),
            if account.pre_output_stream_retry_mode == crate::accounts::StreamRetryMode::Inherit {
                "global"
            } else {
                "account"
            }
            .into(),
        );
        // 全局 tlsBackend 只影响启动时的通用 HTTP 客户端；账号转发用的是账号自己的 TLS profile，
        // 所以不列进账号生效参数。
        for (key, value) in [
            ("authType", json!(account.auth_type)),
            ("headerProfile", json!(account.header_profile)),
            ("headerOverrides", json!(account.header_overrides)),
            ("wireProfile", json!(account.wire_profile)),
            ("tlsProfile", json!(account.tls_profile)),
            ("baseUrl", json!(account.base_url)),
            ("appendBetaQuery", json!(account.append_beta_query)),
            ("usageProjectionMode", json!(account.usage_projection_mode)),
        ] {
            parameters[key] = value;
            sources.insert(key.into(), "account".into());
        }
        let mut field_sources = BTreeMap::new();
        for (key, value) in parameters.as_object().unwrap() {
            let mut leaves = BTreeMap::new();
            leaf_sources(value, &Value::Null, &Value::Null, key, &mut leaves);
            for path in leaves.keys() {
                field_sources.insert(path.clone(), sources[key].clone());
            }
        }
        let capacity = config.accounts.platforms.get(&account.platform);
        let global_max = config
            .accounts
            .effective_global_max_concurrent_requests(account.platform);
        let max_queued = config
            .accounts
            .effective_max_queued_requests(account.platform);
        parameters["globalMaxConcurrentRequests"] = json!(global_max);
        parameters["maxQueuedRequests"] = json!(max_queued);
        field_sources.insert(
            "globalMaxConcurrentRequests".into(),
            if capacity
                .and_then(|value| value.global_max_concurrent_requests)
                .is_some()
            {
                "platform"
            } else {
                "global"
            }
            .into(),
        );
        field_sources.insert(
            "maxQueuedRequests".into(),
            if capacity
                .and_then(|value| value.max_queued_requests)
                .is_some()
            {
                "platform"
            } else {
                "global"
            }
            .into(),
        );
        Ok(json!({"id": id, "platform":account.platform,
            "capacityPartition":{"platform":account.platform,"globalMaxConcurrentRequests":global_max,"maxQueuedRequests":max_queued},
            "parameters": parameters, "sources": field_sources}))
    }
    pub async fn set_model_listed_for_platform(
        &self,
        platform: crate::platform::Platform,
        model: String,
        listed: bool,
    ) -> Result<ModelCapabilityItem, AdminServiceError> {
        let model = crate::models::catalog::normalize_model_id_for_platform(platform, &model);
        let mut status = self.model_capabilities.status_for_platform(platform);
        let item = status
            .models
            .iter_mut()
            .find(|item| item.model == model)
            .ok_or_else(|| invalid("模型不存在"))?;
        item.listed = listed;
        let item = item.clone();
        // 复用现有模型保存事务，保留该模型的来源与价格。
        self.postgres_store
            .save_manual_model_for_platform(platform, &item, None, false)
            .await
            .map_err(internal)?;
        self.model_capabilities
            .load_persisted_status_for_platform(platform, status);
        self.audit(
            "set_model_listed",
            "model_capabilities",
            Some(model),
            true,
            None,
            json!({"platform":platform,"listed": listed}),
        );
        Ok(item)
    }
}

#[derive(Deserialize)]
pub struct PrefixQuery {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub prefix: Option<String>,
}
#[derive(Deserialize)]
pub struct ListedRequest {
    pub listed: bool,
}
pub async fn routes(State(state): State<AdminState>) -> Response {
    Json(state.service.get_routes()).into_response()
}
pub async fn put_routes(
    State(state): State<AdminState>,
    Json(routes): Json<RoutesConfig>,
) -> Response {
    respond(state.service.update_routes(routes))
}
pub async fn route_effective(
    State(state): State<AdminState>,
    Query(query): Query<PrefixQuery>,
) -> Response {
    let config = state.service.runtime.config();
    // 优先按 id 定位；没有 id 时沿用前缀（兼容旧调用）。
    let prefix = match query.id {
        Some(id) => match config.routes.route_by_id(id) {
            Some(route) => route.prefix.clone(),
            None => return respond::<Value>(Err(AdminServiceError::NotFound { id })),
        },
        None => query.prefix.clone().unwrap_or_default(),
    };
    respond(effective_route(&config, &prefix))
}
pub async fn cache_strategies() -> Response {
    Json(cache_strategy_catalog()).into_response()
}
pub async fn account_effective(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    respond(state.service.account_effective(id).await)
}
pub async fn model_listed(
    State(state): State<AdminState>,
    Path(model): Path<String>,
    Query(params): Query<crate::admin::handlers::ModelWritePlatformQuery>,
    Json(body): Json<ListedRequest>,
) -> Response {
    respond(
        state
            .service
            .set_model_listed_for_platform(params.platform, model, body.listed)
            .await,
    )
}

#[path = "config_transfer.rs"]
mod config_transfer;
pub(crate) use config_transfer::publish_runtime_change;
pub use config_transfer::{export_config, import_config};

fn platform_management_usage_overview_request(
    params: &crate::admin::handlers::UsageOverviewQueryParams,
) -> Result<
    Option<(
        crate::common::contracts::platform::Platform,
        crate::usage::UsageOverviewSpec,
    )>,
    AdminServiceError,
> {
    let Some(platform) = params.platform else {
        return Ok(None);
    };
    let spec = crate::usage::resolve_usage_overview_spec(
        chrono::Utc::now(),
        params.timezone.as_deref(),
        params.range.as_deref(),
        params.from.as_deref(),
        params.to.as_deref(),
        params.granularity.as_deref(),
        params.top_n,
    )
    .map_err(|error| AdminServiceError::InvalidCredential(error.to_string()))?;
    Ok(Some((platform, spec)))
}

fn platform_management_usage_overview(overview: serde_json::Value) -> serde_json::Value {
    let series = overview["series"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|point| {
            json!({"bucketStart":point["bucketStart"],"label":point["label"],"metrics":point["all"]})
        })
        .collect::<Vec<_>>();
    json!({
        "generatedAt":overview["generatedAt"],
        "timezone":overview["timezone"],
        "range":overview["range"],
        "platform":overview["platform"],
        "coverage":overview["coverage"],
        "totals":overview["totals"]["all"],
        "billing":overview["external"],
        "series":series,
        "topModels":overview["topModels"],
        "topAccounts":overview["topAccounts"],
        "topKeys":overview["topKeys"],
        "topPaths":overview["topPaths"],
        "topErrors":overview["topErrors"],
        "routes":overview["routes"],
        "accountCostUsd":overview["external"]["accountCostUsd"],
        "rawTokens":overview["external"]["rawTokens"]
    })
}

pub async fn usage_overview(
    State(state): State<AdminState>,
    Query(params): Query<crate::admin::handlers::UsageOverviewQueryParams>,
) -> Response {
    match platform_management_usage_overview_request(&params) {
        Ok(Some((platform, spec))) => {
            let result = state
                .service
                .get_platform_usage_statistics(
                    platform,
                    crate::usage::UsageStatisticsQuery::Overview { spec },
                )
                .map(platform_management_usage_overview);
            return crate::admin::handlers::platform_statistics_response(result);
        }
        Err(error) => return respond::<serde_json::Value>(Err(error)),
        Ok(None) => {}
    }
    // 全部字段来自已物化的汇总表（走 usage 独立连接池、查询闸门与 2 秒缓存），
    // 不再每 30 秒在主业务池上对最长 90 天的 usage_records JSONB 做全表聚合。
    let result = state
        .service
        .get_usage_dashboard_overview(
            params.timezone,
            params.range,
            params.from,
            params.to,
            params.granularity,
            params.top_n,
        )
        .map(|overview| {
            json!({"generatedAt":overview.generated_at,"timezone":overview.timezone,"range":overview.range,
            "totals":overview.totals.all,"billing":overview.external,"series":overview.series.iter().map(|point| json!({"bucketStart":point.bucket_start,"label":point.label,"metrics":point.all})).collect::<Vec<_>>(),
            "topModels":overview.top_models,"topAccounts":overview.top_accounts,"topKeys":overview.top_keys,
            "topPaths":overview.top_paths,"topErrors":overview.top_errors,"routes":overview.routes,
            "accountCostUsd":overview.external.account_cost_usd,"rawTokens":overview.external.raw_tokens})
        });
    respond(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn g5_management_overview_without_platform_selects_legacy_wrapper() {
        let params = crate::admin::handlers::UsageOverviewQueryParams {
            platform: None,
            timezone: Some("UTC".into()),
            range: Some("last7d".into()),
            from: None,
            to: None,
            granularity: Some("day".into()),
            top_n: Some(13),
        };
        assert!(
            platform_management_usage_overview_request(&params)
                .unwrap()
                .is_none()
        );
        assert_eq!(params.range.as_deref(), Some("last7d"));
        assert_eq!(params.granularity.as_deref(), Some("day"));
        assert_eq!(params.top_n, Some(13));
    }

    #[test]
    fn g5_management_overview_gemini_preserves_query_and_platform_coverage() {
        let params = crate::admin::handlers::UsageOverviewQueryParams {
            platform: Some(crate::common::contracts::platform::Platform::Gemini),
            timezone: Some("Asia/Shanghai".into()),
            range: None,
            from: Some("2026-10-01T00:00:00Z".into()),
            to: Some("2026-10-02T00:00:00Z".into()),
            granularity: Some("hour".into()),
            top_n: Some(7),
        };
        let (platform, spec) = platform_management_usage_overview_request(&params)
            .unwrap()
            .expect("Gemini must use the platform-scoped query");
        assert_eq!(
            platform,
            crate::common::contracts::platform::Platform::Gemini
        );
        assert_eq!(spec.timezone, "Asia/Shanghai");
        assert_eq!(
            spec.requested_from.to_rfc3339(),
            "2026-10-01T00:00:00+00:00"
        );
        assert_eq!(spec.requested_to.to_rfc3339(), "2026-10-02T00:00:00+00:00");
        assert_eq!(spec.granularity, "hour");
        assert_eq!(spec.top_n, 7);

        let response = platform_management_usage_overview(json!({
            "generatedAt":"2026-10-02T00:00:00Z","timezone":"Asia/Shanghai","range":{"key":null},
            "platform":"gemini","coverage":{"totalsExact":true},
            "totals":{"all":{"requests":3},"external":{"requests":1}},
            "external":{"accountCostUsd":2.5,"rawTokens":19},
            "series":[{"bucketStart":"2026-10-01T00:00:00Z","label":"08:00","all":{"requests":3},"external":{"requests":1}}],
            "topModels":[],"topAccounts":[],"topKeys":[],"topPaths":[],"topErrors":[],"routes":[]
        }));
        assert_eq!(response["platform"], "gemini");
        assert_eq!(response["coverage"]["totalsExact"], true);
        assert_eq!(response["totals"]["requests"], 3);
        assert_eq!(response["series"][0]["metrics"]["requests"], 3);
        assert_eq!(response["accountCostUsd"], 2.5);
        assert_eq!(response["rawTokens"], 19);
    }

    #[test]
    fn g2_model_rules_normalize_by_the_route_platform() {
        let config = Config::default();
        let mut routes = config.routes.clone();
        // Claude 路由保持原写法，只去空白；Gemini 路由归一成 Gemini 的模型名并去重。
        routes.route_mut("/cc").model_rule.rules = vec![" Shared ".into()];
        let gemini = routes.route_mut("/gemini/gem");
        gemini.model_rule = crate::config::routes::RouteRule {
            mode: crate::config::RouteRuleMode::AllowList,
            rules: vec![" models/Foo* ".into(), "foo*".into()],
        };
        let routes = normalize_routes(routes, &config).unwrap();
        let claude = routes.match_endpoint("/cc/v1/models").unwrap();
        assert_eq!(claude.platform, crate::platform::Platform::Claude);
        assert_eq!(claude.model_rule.rules, vec!["Shared"]);
        let gemini = routes.match_endpoint("/gemini/gem/v1/models").unwrap();
        assert_eq!(gemini.platform, crate::platform::Platform::Gemini);
        assert_eq!(gemini.model_rule.rules, vec!["foo*"]);
    }

    #[test]
    fn g2_gemini_route_model_rules_reject_invalid_wildcards_and_resource_paths() {
        let config = Config::default();
        for value in ["foo*bar", "foo**", "tunedModels/foo", "bad model"] {
            let mut routes = config.routes.clone();
            let route = routes.route_mut("/gemini/gem");
            route.model_rule = crate::config::routes::RouteRule {
                mode: crate::config::RouteRuleMode::AllowList,
                rules: vec![value.into()],
            };
            assert!(normalize_routes(routes, &config).is_err(), "{value}");
        }
    }

    #[test]
    fn admin_routes_take_the_platform_from_the_prefix_and_reject_a_mismatch() {
        let config = Config::default();
        // 管理端发来的路由不用写 platform：/gemini 下的就是 Gemini 路由。
        let mut value = serde_json::to_value(&config.routes).unwrap();
        let list = value.as_array_mut().unwrap();
        list.push(json!({"prefix": "/gemini", "name": "default"}));
        list.push(json!({"prefix": "/gemini/team", "name": "team"}));
        list.push(json!({"prefix": "/dfcache/team", "name": "team"}));
        let routes: RoutesConfig = serde_json::from_value(value).unwrap();
        let saved = normalize_routes(routes, &config).unwrap();
        let platform = |prefix: &str| {
            saved
                .routes
                .iter()
                .find(|route| route.prefix == prefix)
                .unwrap()
                .platform
        };
        assert_eq!(platform("/gemini"), crate::platform::Platform::Gemini);
        assert_eq!(platform("/gemini/team"), crate::platform::Platform::Gemini);
        assert_eq!(platform("/dfcache/team"), crate::platform::Platform::Claude);
        // 命名空间下声明成别的平台：读入就拒绝。
        let mut value = serde_json::to_value(&config.routes).unwrap();
        value
            .as_array_mut()
            .unwrap()
            .push(json!({"prefix": "/gemini/team", "platform": "claude"}));
        assert!(serde_json::from_value::<RoutesConfig>(value).is_err());
        // 代码里拼出来的不一致路由过不了保存校验。
        for (prefix, wrong) in [
            ("/cc", crate::platform::Platform::Gemini),
            ("/dfcache/team", crate::platform::Platform::Gemini),
            ("/gemini/team", crate::platform::Platform::Claude),
        ] {
            let mut routes = config.routes.clone();
            routes.route_mut(prefix).platform = wrong;
            assert!(normalize_routes(routes, &config).is_err(), "{prefix}");
        }
        // 保留名与非法名字。
        for prefix in [
            "/gemini/v1",
            "/gemini/v1beta",
            "/gemini/a/b",
            "/claude/team",
        ] {
            let mut routes = config.routes.clone();
            routes.route_mut(prefix);
            assert!(normalize_routes(routes, &config).is_err(), "{prefix}");
        }
    }

    #[test]
    fn new_claude_routes_cannot_take_a_name_used_by_builtin_addresses() {
        let config = Config::default();
        for prefix in [
            "/dfcache/cc",
            "/dfcache/ha",
            "/dfcache/na",
            "/dfcache/v1",
            "/dfcache/api",
        ] {
            let mut routes = config.routes.clone();
            routes.route_mut(prefix);
            let routes = normalize_routes(routes, &config).unwrap();
            let error =
                reject_new_route_names_shadowed_in_public_addresses(&config.routes, &routes)
                    .unwrap_err();
            assert!(
                matches!(&error, AdminServiceError::InvalidRequest(message) if message.contains("/claude/")),
                "{prefix}: {error:?}"
            );
            // 保存前就有的同名路由不拦，旧配置还能继续保存。
            reject_new_route_names_shadowed_in_public_addresses(&routes, &routes).unwrap();
        }
        // 同名的 Gemini 路由与其它名字不受影响。
        let mut routes = config.routes.clone();
        for prefix in [
            "/gemini/cc",
            "/gemini/api",
            "/dfcache/team",
            "/dfcache/claude",
        ] {
            routes.route_mut(prefix);
        }
        let routes = normalize_routes(routes, &config).unwrap();
        reject_new_route_names_shadowed_in_public_addresses(&config.routes, &routes).unwrap();
    }

    #[test]
    fn effective_route_reports_the_public_prefix() {
        let mut config = Config::default();
        config.routes.route_mut("/dfcache/team");
        config.routes.route_mut("/gemini");
        config.routes.route_mut("/gemini/team");
        for (prefix, public) in [
            ("", "/claude"),
            ("/cc", "/claude/cc"),
            ("/dfcache/team", "/claude/team"),
            ("/gemini", "/gemini"),
            ("/gemini/team", "/gemini/team"),
        ] {
            let value = effective_route(&config, prefix).unwrap();
            assert_eq!(value["prefix"], prefix);
            assert_eq!(value["publicPrefix"], public, "{prefix}");
        }
    }

    #[test]
    fn admin_routes_accept_the_legacy_platform_switches_and_save_single_platform_routes() {
        // 旧客户端 / 旧配置还会发来 platforms：读入时转换，Gemini 入口拆到 /gemini 命名空间下。
        let config = Config::default();
        let mut value = serde_json::to_value(&config.routes).unwrap();
        value.as_array_mut().unwrap().push(json!({
            "prefix": "/dfcache/both", "name": "both",
            "cachePolicy": {"cacheType": "prefix_tool"},
            "platforms": {"claude": {"enabled": true}, "gemini": {"enabled": true,
                "modelRule": {"mode": "allow_list", "rules": ["models/Gemini-X"]}}}
        }));
        let routes: RoutesConfig = serde_json::from_value(value).unwrap();
        let saved = normalize_routes(routes, &config).unwrap();
        let find = |prefix: &str| saved.routes.iter().find(|route| route.prefix == prefix);
        let claude = find("/dfcache/both").unwrap();
        let gemini = find("/gemini/both").unwrap();
        assert_eq!(claude.platform, crate::platform::Platform::Claude);
        assert_eq!(gemini.platform, crate::platform::Platform::Gemini);
        assert_eq!(gemini.name, "both (Gemini)");
        assert_eq!(gemini.model_rule.rules, vec!["gemini-x"]);
        assert!(gemini.id > 0 && gemini.id != claude.id);
        let serialized = serde_json::to_value(&saved).unwrap();
        assert!(
            serialized
                .as_array()
                .unwrap()
                .iter()
                .all(|route| route.get("platforms").is_none())
        );
    }

    #[test]
    fn g2_effective_route_exposes_the_route_platform_and_its_model_rule() {
        let mut config = Config::default();
        let route = config.routes.route_mut("/gemini/cc");
        route.model_rule = crate::config::routes::RouteRule {
            mode: crate::config::RouteRuleMode::AllowList,
            rules: vec!["foo".into()],
        };
        let value = effective_route(&config, "/gemini/cc").unwrap();
        assert_eq!(value["platform"], "gemini");
        assert_eq!(value["modelRule"]["rules"], json!(["foo"]));
        assert!(value.get("platforms").is_none());
        let value = effective_route(&config, "/ha").unwrap();
        assert_eq!(value["platform"], "claude");
    }
    #[test]
    fn cache_strategy_catalog_lists_platform_bound_strategies_and_capabilities() {
        let catalog = cache_strategy_catalog();
        let all = json!([
            "no_cache",
            "current_high_cache",
            "prefix_tool",
            "stable_segment_cache",
            "prefix_tool_plus",
            "bounded_high_cache"
        ]);
        let platforms = catalog["platforms"].as_array().unwrap();
        assert_eq!(
            platforms
                .iter()
                .map(|platform| platform["platform"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["claude", "gemini"]
        );
        for platform in platforms {
            assert_eq!(platform["strategies"], all, "{}", platform["platform"]);
            assert_eq!(platform["defaultStrategy"], "current_high_cache");
        }
        let (claude, gemini) = (&platforms[0], &platforms[1]);
        assert_eq!(
            claude["capabilities"],
            json!({"cacheWrite":true,"cacheWriteTtlSplit":true,"explicitCacheMarker":true})
        );
        assert_eq!(
            gemini["capabilities"],
            json!({"cacheWrite":false,"cacheWriteTtlSplit":false,"explicitCacheMarker":false})
        );
        let ignored = |platform: &Value| {
            platform["ignoredParameters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        // Gemini 没有缓存写：写入专属参数全部列为不生效；Claude 没有不生效的缓存 / usage 参数。
        for field in [
            "cachePolicy.creationControl",
            "reportedUsage.cacheCreation",
            "cachePolicy.prefixToolPlus.creationFrequency",
            "cacheTtl.account",
        ] {
            assert!(
                ignored(gemini).iter().any(|value| value == field),
                "{field}"
            );
        }
        assert!(ignored(claude).iter().all(|value| {
            !value.starts_with("cachePolicy.")
                && !value.starts_with("reportedUsage.")
                && !value.starts_with("cacheTtl.")
        }));
        let strategies = catalog["strategies"].as_array().unwrap();
        assert_eq!(
            strategies
                .iter()
                .map(|strategy| strategy["type"].clone())
                .collect::<Vec<_>>(),
            all.as_array().unwrap().clone()
        );
        for strategy in strategies {
            assert_eq!(strategy["platforms"], json!(["claude", "gemini"]));
        }
    }

    #[test]
    fn effective_route_reports_the_strategy_bound_to_the_route_platform() {
        let mut config = Config::default();
        let route = config.routes.route_mut("/gemini/cc");
        route.cache_policy.cache_type = Some(crate::config::PromptCacheStrategyType::PrefixTool);
        let value = effective_route(&config, "/gemini/cc").unwrap();
        assert_eq!(value["platform"], "gemini");
        assert_eq!(value["cacheStrategy"], "prefix_tool");
        assert_eq!(value["cacheWrite"], false);
        let ignored = value["ignoredParameters"].as_array().unwrap();
        assert!(ignored.contains(&json!("cachePolicy.creationControl")));
        assert!(ignored.contains(&json!("features.historySanitize")));
        // Claude 路由：有缓存写，没有不生效的缓存参数。
        let value = effective_route(&config, "/na").unwrap();
        assert_eq!(value["platform"], "claude");
        assert_eq!(value["cacheStrategy"], "no_cache");
        assert_eq!(value["cacheWrite"], true);
        assert!(
            value["ignoredParameters"]
                .as_array()
                .unwrap()
                .iter()
                .all(|field| !field.as_str().unwrap().starts_with("cachePolicy."))
        );
        // 路由停用时入口不挂策略。
        config.routes.route_mut("/gemini/cc").enabled = false;
        let value = effective_route(&config, "/gemini/cc").unwrap();
        assert_eq!(value["platform"], "gemini");
        assert_eq!(value["cacheStrategy"], Value::Null);
    }

    #[test]
    fn admin_routes_accept_every_builtin_platform_strategy_binding() {
        use crate::common::contracts::platform::Platform;
        let config = Config::default();
        for strategy in crate::config::PromptCacheStrategyType::ALL {
            for platform in Platform::ALL {
                let prefix = match crate::config::routes::platform_route_namespace(platform) {
                    Some(namespace) => format!("{namespace}/bound"),
                    None => "/dfcache/bound".to_string(),
                };
                let mut routes = config.routes.clone();
                let route = routes.route_mut(&prefix);
                route.cache_policy.cache_type = Some(strategy);
                let normalized = normalize_routes(routes, &config).unwrap();
                let saved = normalized
                    .routes
                    .iter()
                    .find(|route| route.prefix == prefix)
                    .unwrap();
                assert_eq!(saved.platform, platform, "{strategy:?}");
                assert_eq!(saved.cache_strategy_type(), strategy);
            }
        }
    }

    #[test]
    fn admin_proxy_masks_both_global_and_account_credentials() {
        assert_eq!(
            masked_proxy(Some("http://alice:secret@127.0.0.1:3128".into())).unwrap(),
            "http://***:***@127.0.0.1:3128/"
        );
        assert_eq!(masked_proxy(None), None);
        let missing: UpdateRuntimeConfigRequest = serde_json::from_value(json!({})).unwrap();
        let clear: UpdateRuntimeConfigRequest =
            serde_json::from_value(json!({"proxyUrl":null})).unwrap();
        assert_eq!(missing.proxy_url, None);
        assert_eq!(clear.proxy_url, Some(None));
    }
    #[test]
    fn admin_routes_normalize_validate_and_preserve_disabled_routes() {
        let config = Config::default();
        let mut routes = config.routes.clone();
        routes.route_mut(" /dfcache/team/// ").enabled = false;
        let normalized = normalize_routes(routes, &config).unwrap();
        assert!(
            normalized
                .routes
                .iter()
                .any(|r| r.prefix == "/dfcache/team" && !r.enabled)
        );
        // 根级自定义前缀会和内置入口、/api、/ui 抢路径，管理端保存必须拒绝。
        let mut rooted = normalized.clone();
        rooted
            .routes
            .push(crate::config::routes::RouteConfig::new("/team"));
        assert!(normalize_routes(rooted, &config).is_err());
        let mut duplicate = normalized.clone();
        duplicate
            .routes
            .push(crate::config::routes::RouteConfig::new("cc/"));
        assert!(normalize_routes(duplicate, &config).is_err());
        let mut missing = normalized.clone();
        missing.routes.retain(|r| r.prefix != "/cc");
        assert!(normalize_routes(missing, &config).is_err());
        // 模型通配符只能在末尾；路由场景应用也走这里，不能绕过。
        let mut wildcard = normalized;
        wildcard.route_mut("/cc").model_rule.rules = vec!["claude-*-opus".into()];
        let err = normalize_routes(wildcard, &config).unwrap_err();
        assert!(err.to_string().contains("通配符"), "{err}");
    }
    #[test]
    fn admin_routes_removal_is_blocked_while_a_request_key_still_allows_the_prefix() {
        let config = Config::default();
        let before = config.routes.clone();
        let mut after = before.clone();
        after.routes.retain(|route| route.prefix != "/ha");
        let policies = vec![
            RequestApiKeyPolicy {
                api_key: "sk-team-a-12345678".into(),
                name: "team-a".into(),
                enabled: true,
                request_admission: None,
                usage_limits: Vec::new(),
                allowed_routes: vec!["/ha/".into(), "/cc".into()],
            },
            RequestApiKeyPolicy {
                api_key: "sk-team-b-12345678".into(),
                name: String::new(),
                enabled: true,
                request_admission: None,
                usage_limits: Vec::new(),
                allowed_routes: vec!["/cc".into()],
            },
        ];
        let err = reject_removing_routes_referenced_by_keys(&before, &after, &policies)
            .expect_err("removing /ha must be blocked while team-a allows it");
        let message = err.to_string();
        assert!(message.contains("team-a"), "{message}");
        assert!(message.contains("/ha"), "{message}");
        assert!(
            !message.contains("sk-team"),
            "密钥明文不能出现在错误里: {message}"
        );
        // 没有 Key 引用的前缀可以删；根前缀在 policy 里写成 "/" 也能对上。
        assert!(reject_removing_routes_referenced_by_keys(&before, &after, &policies[1..]).is_ok());
        let mut without_root = before.clone();
        without_root.routes.retain(|route| !route.prefix.is_empty());
        let root_policy = vec![RequestApiKeyPolicy {
            api_key: "sk-root-12345678".into(),
            name: "root".into(),
            enabled: true,
            request_admission: None,
            usage_limits: Vec::new(),
            allowed_routes: vec!["/".into()],
        }];
        let err = reject_removing_routes_referenced_by_keys(&before, &without_root, &root_policy)
            .expect_err("root prefix written as / must still match");
        assert!(err.to_string().contains("root"));
        assert!(reject_removing_routes_referenced_by_keys(&before, &before, &root_policy).is_ok());
    }
    #[test]
    fn admin_routes_effective_marks_explicit_global_and_builtin_sources() {
        let mut config = Config::default();
        config.route_features.defaults.history_sanitize = true;
        config.routes.route_mut("/cc").features.history_sanitize = Some(false);
        let value = effective_route(&config, "/cc/").unwrap();
        assert_eq!(value["sources"]["features.historySanitize"], "route");
        assert_eq!(
            value["sources"]["features.thinkingModelName"],
            "builtin_default"
        );
        let value = effective_route(&config, "/na").unwrap();
        assert_eq!(
            value["sources"]["features.historySanitize"],
            "global_template"
        );
        assert_eq!(value["features"]["historySanitize"], true);
        assert!(effective_route(&config, "/missing").is_err());
    }
}
