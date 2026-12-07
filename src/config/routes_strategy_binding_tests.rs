//! 路由 → 平台 → 缓存策略的绑定：策略声明绑定的平台，路由只能挂它绑定的每个平台都绑定了的策略。
use super::*;
use crate::config::{
    cache_strategy_platforms, default_cache_strategy_for_platform, platform_supports_cache_strategy,
};

use PromptCacheStrategyType::{
    BoundedHighCache, CurrentHighCache, NoCache, PrefixTool, PrefixToolPlus, StableSegmentCache,
};

fn route(
    prefix: &str,
    strategy: Option<PromptCacheStrategyType>,
    claude: bool,
    gemini: bool,
) -> RouteConfig {
    let mut route = RouteConfig::new(prefix);
    route.cache_policy.cache_type = strategy;
    route.platforms.claude.enabled = claude;
    route.platforms.gemini.enabled = gemini;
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

/// 当前内置绑定表：六种策略都绑定了 Claude 与 Gemini（Gemini 的无缓存写由平台能力位在整形核心施加）。
/// 改绑定关系是产品决定，要连同这条断言一起改。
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
fn route_binds_the_platforms_whose_entry_is_enabled() {
    assert_eq!(
        RouteConfig::new("/dfcache/a").bound_platforms(),
        vec![Platform::Claude],
        "缺省只绑定 Claude"
    );
    assert_eq!(
        route("/dfcache/a", None, false, true).bound_platforms(),
        vec![Platform::Gemini]
    );
    assert_eq!(
        route("/dfcache/a", None, true, true).bound_platforms(),
        vec![Platform::Claude, Platform::Gemini]
    );
    assert!(
        route("/dfcache/a", None, false, false)
            .bound_platforms()
            .is_empty()
    );
    let mut stopped = route("/dfcache/a", None, false, true);
    stopped.enabled = false;
    assert_eq!(
        stopped.bound_platforms(),
        vec![Platform::Gemini],
        "路由停用不改变绑定关系"
    );
    assert_eq!(
        route("/dfcache/a", None, true, false).cache_strategy_type(),
        CurrentHighCache
    );
    assert_eq!(
        route("/dfcache/a", Some(PrefixToolPlus), true, false).cache_strategy_type(),
        PrefixToolPlus
    );
}

#[test]
fn strategy_not_bound_to_a_bound_platform_is_rejected_with_route_platform_and_choices() {
    for strategy in PromptCacheStrategyType::ALL {
        // 只绑定 Claude：受限表里 Claude 全部可选。
        check_restricted(route("/dfcache/c", Some(strategy), true, false)).unwrap();
        // 没有绑定任何平台：没有约束。
        check_restricted(route("/dfcache/none", Some(strategy), false, false)).unwrap();
        let allowed = matches!(strategy, NoCache | PrefixTool);
        for (claude, label) in [(false, "只绑 Gemini"), (true, "同时绑 Claude 与 Gemini")] {
            let result = check_restricted(route("/dfcache/g", Some(strategy), claude, true));
            assert_eq!(result.is_ok(), allowed, "{strategy:?} {label}");
            if let Err(message) = result {
                assert!(message.contains("/dfcache/g"), "{message}");
                assert!(message.contains(strategy.as_str()), "{message}");
                assert!(message.contains("gemini"), "{message}");
                assert!(message.contains("no_cache、prefix_tool"), "{message}");
                assert!(!message.contains("claude"), "只报不支持的平台：{message}");
            }
        }
    }
}

#[test]
fn binding_check_covers_default_strategy_stopped_routes_and_root_prefix() {
    // 没写 cacheType 时按默认策略 current_high_cache 校验。
    let message = check_restricted(route("/dfcache/default", None, false, true)).unwrap_err();
    assert!(message.contains("current_high_cache"), "{message}");
    // 停用的路由也要校验：重新启用时绑定必须仍然有效。
    let mut stopped = route("/dfcache/stopped", Some(BoundedHighCache), false, true);
    stopped.enabled = false;
    assert!(check_restricted(stopped).is_err());
    // 平台入口关掉后不再受该平台约束。
    check_restricted(route("/dfcache/off", Some(BoundedHighCache), true, false)).unwrap();
    // 根路由的前缀是空串，报错里显示为 /。
    let mut routes = RoutesConfig::default();
    let root = routes.route_mut("");
    root.platforms.gemini.enabled = true;
    root.cache_policy.cache_type = Some(StableSegmentCache);
    let message = routes
        .validate_platform_strategies_with(restricted_supports, restricted_available)
        .unwrap_err();
    assert!(message.starts_with("路由 / 的缓存策略"), "{message}");
    // 平台没有任何可选策略时报“无”。
    let mut routes = RoutesConfig::default();
    routes
        .routes
        .push(route("/dfcache/empty", Some(NoCache), false, true));
    let message = routes
        .validate_platform_strategies_with(|_, _| false, |_| Vec::new())
        .unwrap_err();
    assert!(message.ends_with("该平台可选的策略：无"), "{message}");
}

#[test]
fn builtin_table_accepts_every_strategy_on_every_platform_combination() {
    let config = Config::default();
    for strategy in PromptCacheStrategyType::ALL {
        for (claude, gemini) in [(true, false), (false, true), (true, true), (false, false)] {
            let mut routes = RoutesConfig::default();
            routes
                .routes
                .push(route("/dfcache/bind", Some(strategy), claude, gemini));
            let routes = routes.assign_route_ids();
            routes.validate().unwrap();
            routes.validate_with_config(&config).unwrap();
        }
    }
    // 内置四条路由打开 Gemini 入口后仍然合法（现网配置的形状）。
    let mut routes = RoutesConfig::default();
    for route in &mut routes.routes {
        route.platforms.gemini.enabled = true;
    }
    routes.validate_with_config(&config).unwrap();
}

#[test]
fn validate_runs_the_binding_check_on_the_save_and_load_path() {
    // validate() → validate_platform_strategies()：用内置表时合法配置全部通过，
    // 两个入口结论一致，保证保存、导入、启动加载都经过绑定校验。
    let routes: RoutesConfig = serde_json::from_value(json!([
        {"prefix": "/dfcache/gem", "cachePolicy": {"cacheType": "prefix_tool"},
         "platforms": {"claude": {"enabled": false}, "gemini": {"enabled": true}}},
        {"prefix": "/dfcache/cla", "cachePolicy": {"cacheType": "bounded_high_cache"}}
    ]))
    .unwrap();
    let routes = routes.with_builtin_path_defaults();
    routes.validate().unwrap();
    routes.validate_platform_strategies().unwrap();
    routes.validate_with_config(&Config::default()).unwrap();
    let gem = routes
        .routes
        .iter()
        .find(|route| route.prefix == "/dfcache/gem")
        .unwrap();
    assert_eq!(gem.bound_platforms(), vec![Platform::Gemini]);
    assert_eq!(gem.cache_strategy_type(), PrefixTool);
}

#[test]
fn compiled_route_exposes_the_strategy_of_each_enabled_platform_entry() {
    let mut routes = RoutesConfig::default();
    routes
        .routes
        .push(route("/dfcache/gem", Some(PrefixTool), false, true));
    routes
        .routes
        .push(route("/dfcache/both", Some(StableSegmentCache), true, true));
    let mut stopped = route("/dfcache/stopped", Some(BoundedHighCache), true, true);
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
    let gem = find("/dfcache/gem");
    assert_eq!(
        gem.cache_strategy_for_platform(Platform::Gemini),
        Some(PrefixTool)
    );
    assert_eq!(gem.cache_strategy_for_platform(Platform::Claude), None);
    let both = find("/dfcache/both");
    for platform in Platform::ALL {
        assert_eq!(
            both.cache_strategy_for_platform(platform),
            Some(StableSegmentCache)
        );
    }
    let stopped = find("/dfcache/stopped");
    for platform in Platform::ALL {
        assert_eq!(stopped.cache_strategy_for_platform(platform), None);
    }
    let na = find("/na");
    assert_eq!(
        na.cache_strategy_for_platform(Platform::Claude),
        Some(NoCache)
    );
    assert_eq!(na.cache_strategy_for_platform(Platform::Gemini), None);
}
