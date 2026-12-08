//! 路由 → 平台 → 缓存策略：策略声明它绑定的平台（可以多个），路由属于一个平台（由前缀决定），
//! 路由只能挂绑定了它那个平台的策略。
use super::*;
use crate::config::{
    cache_strategy_platforms, default_cache_strategy_for_platform, platform_supports_cache_strategy,
};

use PromptCacheStrategyType::{
    BoundedHighCache, CurrentHighCache, NoCache, PrefixTool, PrefixToolPlus, StableSegmentCache,
};

/// 某个平台下名为 `name` 的路由前缀：Claude 是 `/dfcache/{name}`，Gemini 是 `/gemini/{name}`。
fn prefix(name: &str, platform: Platform) -> String {
    match platform_route_namespace(platform) {
        Some(namespace) => format!("{namespace}/{name}"),
        None => format!("{CUSTOM_ROUTE_PREFIX}{name}"),
    }
}

fn route(name: &str, platform: Platform, strategy: Option<PromptCacheStrategyType>) -> RouteConfig {
    let mut route = RouteConfig::new(prefix(name, platform));
    assert_eq!(route.platform, platform);
    route.cache_policy.cache_type = strategy;
    route
}

/// 测试用的受限绑定表：Gemini 只绑定 no_cache 与 prefix_tool，Claude 绑定全部。
fn restricted_supports(platform: Platform, strategy: PromptCacheStrategyType) -> bool {
    platform == Platform::Claude || matches!(strategy, NoCache | PrefixTool)
}

fn restricted_available(platform: Platform) -> Vec<PromptCacheStrategyType> {
    PromptCacheStrategyType::ALL
        .into_iter()
        .filter(|strategy| restricted_supports(platform, *strategy))
        .collect()
}

fn check_restricted(route: RouteConfig) -> Result<(), String> {
    let mut routes = RoutesConfig::default();
    routes.routes.push(route);
    routes.validate_platform_strategies_with(restricted_supports, restricted_available)
}

/// 新增枚举值时这里编译不过，提醒同步 `ALL`。
fn display_index(strategy: PromptCacheStrategyType) -> usize {
    match strategy {
        NoCache => 0,
        CurrentHighCache => 1,
        PrefixTool => 2,
        StableSegmentCache => 3,
        PrefixToolPlus => 4,
        BoundedHighCache => 5,
    }
}

#[test]
fn strategy_list_is_complete_ordered_and_matches_wire_names() {
    assert_eq!(PromptCacheStrategyType::ALL.len(), 6);
    for (index, strategy) in PromptCacheStrategyType::ALL.into_iter().enumerate() {
        assert_eq!(display_index(strategy), index, "{strategy:?}");
        assert_eq!(
            serde_json::to_value(strategy).unwrap(),
            json!(strategy.as_str()),
            "as_str 必须与配置里的写法一致"
        );
        let parsed: PromptCacheStrategyType =
            serde_json::from_value(json!(strategy.as_str())).unwrap();
        assert_eq!(parsed, strategy);
    }
}

#[test]
fn every_strategy_declares_platforms_and_both_views_agree() {
    for strategy in PromptCacheStrategyType::ALL {
        let platforms = cache_strategy_platforms(strategy);
        assert!(!platforms.is_empty(), "{strategy:?} 没有绑定任何平台");
        let unique = platforms.iter().collect::<BTreeSet<_>>();
        assert_eq!(unique.len(), platforms.len(), "{strategy:?} 重复绑定平台");
    }
    for platform in Platform::ALL {
        let strategies = platform_cache_strategies(platform);
        assert!(!strategies.is_empty(), "{platform:?} 没有可选策略");
        assert!(
            strategies.contains(&NoCache),
            "{platform:?} 必须能选 no_cache（不做缓存整形）"
        );
        let mut ordered = strategies.clone();
        ordered.sort_by_key(|strategy| display_index(*strategy));
        assert_eq!(strategies, ordered, "平台策略列表保持展示顺序");
        for strategy in PromptCacheStrategyType::ALL {
            let supported = platform_supports_cache_strategy(platform, strategy);
            assert_eq!(strategies.contains(&strategy), supported);
            assert_eq!(
                cache_strategy_platforms(strategy).contains(&platform),
                supported
            );
        }
        let default = default_cache_strategy_for_platform(platform).unwrap();
        assert!(strategies.contains(&default));
    }
}

/// 当前内置绑定表：六种策略都绑定了 Claude 与 Gemini（一个策略可以绑定多个平台；Gemini 的无缓存写
/// 由平台能力位在整形核心施加）。改绑定关系是产品决定，要连同这条断言一起改。
#[test]
fn builtin_binding_table_is_six_strategies_on_claude_and_gemini() {
    for strategy in PromptCacheStrategyType::ALL {
        assert_eq!(
            cache_strategy_platforms(strategy),
            [Platform::Claude, Platform::Gemini],
            "{strategy:?}"
        );
    }
    for platform in Platform::ALL {
        assert_eq!(
            platform_cache_strategies(platform),
            PromptCacheStrategyType::ALL.to_vec()
        );
        assert_eq!(
            default_cache_strategy_for_platform(platform),
            Some(CurrentHighCache)
        );
    }
}

#[test]
fn route_strategy_defaults_to_current_high_cache() {
    assert_eq!(
        route("a", Platform::Claude, None).cache_strategy_type(),
        CurrentHighCache
    );
    assert_eq!(
        route("a", Platform::Gemini, None).cache_strategy_type(),
        CurrentHighCache
    );
    assert_eq!(
        route("a", Platform::Gemini, Some(PrefixToolPlus)).cache_strategy_type(),
        PrefixToolPlus
    );
}

#[test]
fn strategy_not_bound_to_the_route_platform_is_rejected_with_route_platform_and_choices() {
    for strategy in PromptCacheStrategyType::ALL {
        // Claude 路由：受限表里 Claude 绑定了全部策略。
        check_restricted(route("c", Platform::Claude, Some(strategy))).unwrap();
        // Gemini 路由：只能选绑定了 Gemini 的那两种。
        let allowed = matches!(strategy, NoCache | PrefixTool);
        let result = check_restricted(route("g", Platform::Gemini, Some(strategy)));
        assert_eq!(result.is_ok(), allowed, "{strategy:?}");
        if let Err(message) = result {
            assert!(message.contains("/gemini/g"), "{message}");
            assert!(message.contains(strategy.as_str()), "{message}");
            assert!(message.contains("gemini"), "{message}");
            assert!(message.contains("no_cache、prefix_tool"), "{message}");
            assert!(!message.contains("claude"), "{message}");
        }
    }
}

#[test]
fn binding_check_covers_default_strategy_stopped_routes_and_root_prefix() {
    // 没写 cacheType 时按默认策略 current_high_cache 校验。
    let message = check_restricted(route("default", Platform::Gemini, None)).unwrap_err();
    assert!(message.contains("current_high_cache"), "{message}");
    // 停用的路由也要校验：重新启用时绑定必须仍然有效。
    let mut stopped = route("stopped", Platform::Gemini, Some(BoundedHighCache));
    stopped.enabled = false;
    assert!(check_restricted(stopped).is_err());
    // 同一个策略换到绑定了它的平台就合法。
    check_restricted(route("claude", Platform::Claude, Some(BoundedHighCache))).unwrap();
    // Gemini 的默认路由 /gemini 同样要校验。
    let mut default_route = RouteConfig::new("/gemini");
    default_route.cache_policy.cache_type = Some(StableSegmentCache);
    let message = check_restricted(default_route).unwrap_err();
    assert!(message.starts_with("路由 /gemini 的缓存策略"), "{message}");
    // 平台没有任何可选策略时报“无”；根路由的前缀是空串，报错里显示为 /。
    let message = RoutesConfig::default()
        .validate_platform_strategies_with(|_, _| false, |_| Vec::new())
        .unwrap_err();
    assert!(message.starts_with("路由 / 的缓存策略"), "{message}");
    assert!(message.ends_with("该平台可选的策略：无"), "{message}");
}

#[test]
fn builtin_table_accepts_every_strategy_on_every_platform() {
    let config = Config::default();
    for strategy in PromptCacheStrategyType::ALL {
        for platform in Platform::ALL {
            let mut routes = RoutesConfig::default();
            routes.routes.push(route("bind", platform, Some(strategy)));
            let routes = routes.assign_route_ids();
            routes.validate().unwrap();
            routes.validate_with_config(&config).unwrap();
        }
        // Gemini 的默认路由也能选每一种策略。
        let mut routes = RoutesConfig::default();
        routes.route_mut("/gemini").cache_policy.cache_type = Some(strategy);
        routes
            .assign_route_ids()
            .validate_with_config(&config)
            .unwrap();
    }
}

#[test]
fn validate_runs_the_binding_check_on_the_save_and_load_path() {
    // validate() → validate_platform_strategies()：新形态与两种旧形态（读入时转换）都经过绑定校验。
    let routes: RoutesConfig = serde_json::from_value(json!([
        {"prefix": "/gemini/gem", "cachePolicy": {"cacheType": "prefix_tool"}},
        {"prefix": "/dfcache/old", "cachePolicy": {"cacheType": "stable_segment_cache"},
         "platforms": {"claude": {"enabled": false}, "gemini": {"enabled": true}}},
        {"prefix": "/dfcache/mid", "platform": "gemini", "cachePolicy": {"cacheType": "no_cache"}},
        {"prefix": "/dfcache/cla", "cachePolicy": {"cacheType": "bounded_high_cache"}}
    ]))
    .unwrap();
    let routes = routes.with_builtin_path_defaults();
    routes.validate().unwrap();
    routes.validate_platform_strategies().unwrap();
    routes.validate_with_config(&Config::default()).unwrap();
    let find = |prefix: &str| {
        routes
            .routes
            .iter()
            .find(|route| route.prefix == prefix)
            .unwrap()
    };
    assert_eq!(find("/gemini/gem").platform, Platform::Gemini);
    assert_eq!(find("/gemini/gem").cache_strategy_type(), PrefixTool);
    assert_eq!(find("/gemini/old").platform, Platform::Gemini);
    assert_eq!(
        find("/gemini/old").cache_strategy_type(),
        StableSegmentCache
    );
    assert_eq!(find("/gemini/mid").platform, Platform::Gemini);
    assert_eq!(find("/gemini/mid").cache_strategy_type(), NoCache);
    assert_eq!(find("/dfcache/cla").platform, Platform::Claude);
}

#[test]
fn compiled_route_exposes_the_strategy_of_its_platform_entry() {
    let mut routes = RoutesConfig::default();
    routes
        .routes
        .push(route("gem", Platform::Gemini, Some(PrefixTool)));
    let mut stopped = route("stopped", Platform::Gemini, Some(BoundedHighCache));
    stopped.enabled = false;
    routes.routes.push(stopped);
    let compiled = routes.compile();
    let find = |prefix: &str| {
        compiled
            .routes
            .iter()
            .find(|route| route.config.prefix == prefix)
            .unwrap()
    };
    let gem = find("/gemini/gem");
    assert_eq!(gem.platform(), Platform::Gemini);
    assert_eq!(
        gem.cache_strategy_for_platform(Platform::Gemini),
        Some(PrefixTool)
    );
    assert_eq!(gem.cache_strategy_for_platform(Platform::Claude), None);
    let stopped = find("/gemini/stopped");
    for platform in Platform::ALL {
        assert_eq!(stopped.cache_strategy_for_platform(platform), None);
    }
    let na = find("/na");
    assert_eq!(na.platform(), Platform::Claude);
    assert_eq!(
        na.cache_strategy_for_platform(Platform::Claude),
        Some(NoCache)
    );
    assert_eq!(na.cache_strategy_for_platform(Platform::Gemini), None);
}
