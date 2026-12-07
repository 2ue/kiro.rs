//! 路由绑定单个平台，以及旧形态（按平台各一个入口开关的 `platforms`）读入时的迁移。
use super::*;

fn routes(value: Value) -> RoutesConfig {
    serde_json::from_value(value).unwrap()
}

fn only(value: Value) -> RouteConfig {
    let mut routes = routes(json!([value]));
    assert_eq!(routes.routes.len(), 1, "{routes:?}");
    routes.routes.remove(0)
}

fn rule(mode: RouteRuleMode, values: &[&str]) -> RouteRule {
    RouteRule {
        mode,
        rules: values.iter().map(|value| (*value).to_string()).collect(),
    }
}

fn find<'a>(routes: &'a RoutesConfig, prefix: &str) -> &'a RouteConfig {
    routes
        .routes
        .iter()
        .find(|route| route.prefix == prefix)
        .unwrap_or_else(|| panic!("missing route {prefix}: {routes:?}"))
}

#[test]
fn route_binds_exactly_one_platform_and_defaults_to_claude() {
    // 引入 Gemini 之前的配置没有 platform 字段：读入就是 Claude 路由，写出时也不带这个字段。
    let claude = only(json!({"prefix":"/cc"}));
    assert_eq!(claude.platform, Platform::Claude);
    assert!(claude.enabled_for_platform(Platform::Claude));
    assert!(!claude.enabled_for_platform(Platform::Gemini));
    let serialized = serde_json::to_value(&claude).unwrap();
    assert!(serialized.get("platform").is_none());
    assert!(serialized.get("platforms").is_none());
    assert_eq!(only(json!({"prefix":"/cc","platform":"claude"})), claude);

    let gemini = only(json!({"prefix":"/dfcache/g","platform":"gemini"}));
    assert_eq!(gemini.platform, Platform::Gemini);
    assert!(gemini.enabled_for_platform(Platform::Gemini));
    assert!(!gemini.enabled_for_platform(Platform::Claude));
    let serialized = serde_json::to_value(&gemini).unwrap();
    assert_eq!(serialized["platform"], "gemini");
    assert_eq!(only(serialized), gemini);

    let stopped = only(json!({"prefix":"/dfcache/g","platform":"gemini","enabled":false}));
    for platform in Platform::ALL {
        assert!(!stopped.enabled_for_platform(platform));
    }
    for value in [json!("openai"), json!("Gemini"), json!(null), json!(1)] {
        assert!(
            serde_json::from_value::<RoutesConfig>(
                json!([{"prefix":"/cc","platform":value.clone()}])
            )
            .is_err(),
            "{value}"
        );
    }
}

#[test]
fn default_route_serialization_keeps_the_pre_g2_route_keys() {
    let routes = RoutesConfig::default();
    let serialized = serde_json::to_value(routes).unwrap();
    let expected: BTreeSet<&str> = [
        "id",
        "prefix",
        "name",
        "enabled",
        "cachePolicy",
        "reportedUsage",
        "features",
        "promptInjection",
        "accountRule",
        "modelRule",
    ]
    .into_iter()
    .collect();
    for route in serialized.as_array().unwrap() {
        let keys: BTreeSet<&str> = route
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, expected);
    }
}

#[test]
fn legacy_switches_with_only_claude_enabled_stay_claude_routes() {
    for platforms in [
        json!({}),
        json!({"claude":{}}),
        json!({"gemini":{}}),
        json!({"claude":{},"gemini":{}}),
        json!({"claude":{"enabled":true},"gemini":{"enabled":false}}),
        json!({"claude":{"modelRule":null},"gemini":{"modelRule":null}}),
    ] {
        let route = only(json!({"prefix":"/cc","platforms":platforms,
            "modelRule":{"mode":"deny_list","rules":["blocked"]}}));
        assert_eq!(route.platform, Platform::Claude);
        assert!(route.enabled);
        assert_eq!(
            route.model_rule,
            rule(RouteRuleMode::DenyList, &["blocked"])
        );
        let serialized = serde_json::to_value(&route).unwrap();
        assert!(serialized.get("platforms").is_none());
        assert!(serialized.get("platform").is_none());
    }
    // Claude 入口自己的模型规则替换路由的模型规则；Gemini 入口没开，它的规则丢弃。
    let route = only(
        json!({"prefix":"/cc","modelRule":{"mode":"deny_list","rules":["blocked"]},
        "platforms":{"claude":{"modelRule":{"mode":"allow_list","rules":["claude-only"]}},
            "gemini":{"modelRule":{"mode":"allow_list","rules":["gemini-only"]}}}}),
    );
    assert_eq!(route.platform, Platform::Claude);
    assert_eq!(
        route.model_rule,
        rule(RouteRuleMode::AllowList, &["claude-only"])
    );
}

#[test]
fn legacy_switches_with_only_gemini_enabled_become_gemini_routes() {
    let inherited = only(json!({"prefix":"/dfcache/g","name":"g",
        "modelRule":{"mode":"deny_list","rules":["blocked"]},
        "cachePolicy":{"cacheType":"prefix_tool"},
        "platforms":{"claude":{"enabled":false},"gemini":{"enabled":true,"modelRule":null}}}));
    assert_eq!(inherited.platform, Platform::Gemini);
    assert_eq!(inherited.prefix, "/dfcache/g");
    assert_eq!(
        inherited.model_rule,
        rule(RouteRuleMode::DenyList, &["blocked"])
    );
    assert_eq!(
        inherited.cache_strategy_type(),
        PromptCacheStrategyType::PrefixTool
    );
    // 显式的空规则是覆盖，不是继承。
    let replaced = only(json!({"prefix":"/dfcache/g",
        "modelRule":{"mode":"deny_list","rules":["blocked"]},
        "platforms":{"claude":{"enabled":false},
            "gemini":{"enabled":true,"modelRule":{"mode":"allow_list","rules":[]}}}}));
    assert_eq!(replaced.platform, Platform::Gemini);
    assert_eq!(replaced.model_rule, rule(RouteRuleMode::AllowList, &[]));
    let serialized = serde_json::to_value(&replaced).unwrap();
    assert_eq!(serialized["platform"], "gemini");
    assert!(serialized.get("platforms").is_none());
}

#[test]
fn legacy_switches_with_both_disabled_keep_a_stopped_claude_route() {
    let route = only(json!({"prefix":"/cc","enabled":true,
        "platforms":{"claude":{"enabled":false},"gemini":{"enabled":false}}}));
    assert_eq!(route.platform, Platform::Claude);
    assert!(!route.enabled, "原来所有入口都是 404，迁移后路由停用");
}

#[test]
fn legacy_dual_platform_route_keeps_claude_and_splits_a_gemini_sibling() {
    let migrated = routes(json!([
        {"id":7,"prefix":"/cc","name":"team cc","enabled":true,
         "cachePolicy":{"cacheType":"bounded_high_cache","routeNamespace":true},
         "accountRule":{"mode":"allow_list","rules":["3","9"]},
         "modelRule":{"mode":"deny_list","rules":["shared-blocked"]},
         "platforms":{"claude":{"enabled":true},
            "gemini":{"enabled":true,"modelRule":{"mode":"allow_list","rules":["gemini-2.5-pro"]}}}},
        {"prefix":"","platforms":{"gemini":{"enabled":true}}},
        {"prefix":"/dfcache/team","name":"","platforms":{"gemini":{"enabled":true}}},
        {"prefix":"/ha"}
    ]));
    assert_eq!(
        migrated
            .routes
            .iter()
            .map(|route| (route.prefix.as_str(), route.platform))
            .collect::<Vec<_>>(),
        vec![
            ("/cc", Platform::Claude),
            ("", Platform::Claude),
            ("/dfcache/team", Platform::Claude),
            ("/ha", Platform::Claude),
            ("/dfcache/cc-gemini", Platform::Gemini),
            ("/dfcache/gemini", Platform::Gemini),
            ("/dfcache/team-gemini", Platform::Gemini),
        ]
    );
    let claude = find(&migrated, "/cc");
    let gemini = find(&migrated, "/dfcache/cc-gemini");
    // 原前缀留给 Claude，id、名称与规则不变。
    assert_eq!(claude.id, 7);
    assert_eq!(claude.name, "team cc");
    assert_eq!(
        claude.model_rule,
        rule(RouteRuleMode::DenyList, &["shared-blocked"])
    );
    // 拆出的 Gemini 路由：新 id（待分配）、名称带标记、策略与账号规则照抄、模型规则用 Gemini 入口自己的。
    assert_eq!(gemini.id, 0);
    assert_eq!(gemini.name, "team cc (Gemini)");
    assert!(gemini.enabled);
    assert_eq!(gemini.cache_policy, claude.cache_policy);
    assert_eq!(gemini.account_rule, claude.account_rule);
    assert_eq!(
        gemini.model_rule,
        rule(RouteRuleMode::AllowList, &["gemini-2.5-pro"])
    );
    assert_eq!(find(&migrated, "/dfcache/gemini").name, "/ (Gemini)");
    assert_eq!(
        find(&migrated, "/dfcache/team-gemini").name,
        "/dfcache/team (Gemini)"
    );
    // 转换后的结果合法，并且再读一遍不再变化（幂等）。
    let assigned = migrated
        .clone()
        .with_builtin_path_defaults()
        .assign_route_ids();
    assigned.validate().unwrap();
    assert!(assigned.routes.iter().all(|route| route.id > 0));
    let reread: RoutesConfig =
        serde_json::from_value(serde_json::to_value(&migrated).unwrap()).unwrap();
    assert_eq!(reread, migrated);
}

#[test]
fn gemini_sibling_prefix_avoids_existing_routes_and_respects_name_length() {
    let migrated = routes(json!([
        {"prefix":"/cc","platforms":{"gemini":{"enabled":true}}},
        {"prefix":"/dfcache/cc-gemini"},
        {"prefix":"/dfcache/cc-gemini-2","platform":"gemini"}
    ]));
    assert_eq!(
        find(&migrated, "/dfcache/cc-gemini-3").platform,
        Platform::Gemini
    );
    assert_eq!(migrated.routes.len(), 4);
    let long = format!("/dfcache/{}", "a".repeat(64));
    let migrated = routes(json!([{"prefix":long,"platforms":{"gemini":{"enabled":true}}}]));
    let sibling = migrated
        .routes
        .iter()
        .find(|route| route.platform == Platform::Gemini)
        .unwrap();
    assert_eq!(
        validate_route_prefix(&sibling.prefix).unwrap(),
        sibling.prefix
    );
}

#[test]
fn explicit_platform_wins_over_leftover_legacy_switches() {
    let mut values = vec![json!({"prefix":"/dfcache/g","platform":"gemini",
        "platforms":{"claude":{"enabled":true},"gemini":{"enabled":true}}})];
    assert!(migrate_legacy_route_platforms(&mut values).unwrap());
    assert_eq!(values.len(), 1, "已经是单平台路由，不再拆分");
    assert!(values[0].get("platforms").is_none());
    assert_eq!(values[0]["platform"], "gemini");
    // 没有旧形态时不动，返回 false。
    let before = values.clone();
    assert!(!migrate_legacy_route_platforms(&mut values).unwrap());
    assert_eq!(values, before);
    let mut plain = vec![
        json!({"prefix":"/cc"}),
        json!({"prefix":"/ha","enabled":false}),
    ];
    let before = plain.clone();
    assert!(!migrate_legacy_route_platforms(&mut plain).unwrap());
    assert_eq!(plain, before);
}

#[test]
fn legacy_platform_settings_still_reject_invalid_shapes() {
    for platforms in [
        json!({"openai":{"enabled":true}}),
        json!({"Gemini":{"enabled":true}}),
        json!({"claude":{"enable":false}}),
        json!({"gemini":{"enable":true}}),
        json!({"claude":null}),
        json!({"gemini":null}),
        json!({"claude":{"enabled":null}}),
        json!({"gemini":{"enabled":"true"}}),
        json!(null),
        json!({"gemini":{"modelRule":{"rule":["x"]}}}),
        json!({"claude":{"modelRule":{"rule":["x"]}}}),
    ] {
        let result = serde_json::from_value::<RoutesConfig>(
            json!([{"prefix":"/cc","platforms":platforms.clone()}]),
        );
        assert!(result.is_err(), "{platforms}");
    }
}

#[test]
fn legacy_detection_only_matches_the_old_shape() {
    assert!(has_legacy_route_platforms(
        &json!({"routes":[{"prefix":"/cc"},{"prefix":"/ha","platforms":{}}]})
    ));
    assert!(!has_legacy_route_platforms(
        &json!({"routes":[{"prefix":"/cc"},{"prefix":"/dfcache/g","platform":"gemini"}]})
    ));
    assert!(!has_legacy_route_platforms(&json!({})));
    assert!(!has_legacy_route_platforms(
        &serde_json::to_value(Config::default()).unwrap()
    ));
}

#[test]
fn disabling_the_route_disables_its_platform_entry() {
    let mut routes = RoutesConfig::default();
    let cc = routes.route_mut("/cc");
    cc.enabled = false;
    cc.platform = Platform::Gemini;
    let compiled = routes.compile();
    let route = compiled.match_endpoint("/cc/v1/models").unwrap();
    assert_eq!(route.platform(), Platform::Gemini);
    for platform in Platform::ALL {
        assert!(!route.enabled_for_platform(platform));
        assert!(!compiled.endpoint_enabled_for_platform(platform, "/cc/v1/models"));
        assert!(!compiled.endpoint_enabled_for_platform(platform, "/cc/v1beta/models"));
    }
}

#[test]
fn endpoint_enablement_follows_route_platform_prefix_and_version_boundaries() {
    let mut routes = RoutesConfig::default();
    routes.route_mut("/dfcache/team").platform = Platform::Gemini;
    routes.route_mut("/ha").platform = Platform::Gemini;
    let compiled = routes.compile();
    for (prefix, platform) in [
        ("", Platform::Claude),
        ("/cc", Platform::Claude),
        ("/na", Platform::Claude),
        ("/ha", Platform::Gemini),
        ("/dfcache/team", Platform::Gemini),
    ] {
        let other = if platform == Platform::Claude {
            Platform::Gemini
        } else {
            Platform::Claude
        };
        for suffix in ["/v1", "/v1/", "/v1/models", "/v1/models/a:generateContent"] {
            let endpoint = format!("{prefix}{suffix}");
            assert!(
                compiled.endpoint_enabled_for_platform(platform, &endpoint),
                "{platform:?}: {endpoint}"
            );
            assert!(
                !compiled.endpoint_enabled_for_platform(other, &endpoint),
                "{other:?}: {endpoint}"
            );
            assert_eq!(
                compiled.endpoint_enabled(&endpoint),
                platform == Platform::Claude
            );
        }
        for suffix in [
            "/v1beta",
            "/v1beta/",
            "/v1beta/models",
            "/v1beta/models/a:generateContent",
        ] {
            let endpoint = format!("{prefix}{suffix}");
            // v1beta 只有 Gemini 协议使用：只在绑定 Gemini 的路由上可用。
            assert_eq!(
                compiled.endpoint_enabled_for_platform(Platform::Gemini, &endpoint),
                platform == Platform::Gemini,
                "{endpoint}"
            );
            assert!(
                !compiled.endpoint_enabled_for_platform(Platform::Claude, &endpoint),
                "{endpoint}"
            );
            assert!(!compiled.endpoint_enabled(&endpoint));
        }
        for suffix in [
            "/v1x/models",
            "/v1beta2/models",
            "/v1betamax",
            "/team/v1/models",
            "/v2/models",
            "/v1?key=fixture",
        ] {
            let endpoint = format!("{prefix}{suffix}");
            for platform in Platform::ALL {
                assert!(
                    !compiled.endpoint_enabled_for_platform(platform, &endpoint),
                    "{platform:?}: {endpoint}"
                );
            }
        }
    }
    for endpoint in [
        "/missing/v1/models",
        "/cc-other/v1/models",
        "/dfcache/team-other/v1/models",
        "/dfcache/missing/v1beta/models",
        "v1/models",
        "",
    ] {
        for platform in Platform::ALL {
            assert!(
                !compiled.endpoint_enabled_for_platform(platform, endpoint),
                "{platform:?}: {endpoint}"
            );
        }
    }
}

#[test]
fn changing_the_route_platform_keeps_the_rest_of_the_compiled_route() {
    let config = Config::default();
    let routes = config.routes.clone();
    let baseline = routes.compile_with_config(&config);
    let mut changed = routes;
    let cc = changed.route_mut("/cc");
    cc.platform = Platform::Gemini;
    cc.model_rule = rule(RouteRuleMode::AllowList, &["only-gemini"]);
    let round_trip: RoutesConfig =
        serde_json::from_value(serde_json::to_value(&changed).unwrap()).unwrap();
    assert_eq!(round_trip, changed);
    let compiled = round_trip.compile_with_config(&config);
    let old = baseline.match_endpoint("/cc/v1/models").unwrap();
    let new = compiled.match_endpoint("/cc/v1beta/models").unwrap();
    assert_eq!(old.platform(), Platform::Claude);
    assert_eq!(new.platform(), Platform::Gemini);
    assert_eq!(new.cache_policy, old.cache_policy);
    assert_eq!(new.features, old.features);
    assert_eq!(new.config.prompt_injection, old.config.prompt_injection);
    assert_eq!(new.config.account_rule, old.config.account_rule);
    assert_eq!(new.config.model_rule.rules, vec!["only-gemini"]);
    assert_eq!(
        new.cache_strategy_for_platform(Platform::Gemini),
        old.cache_strategy_for_platform(Platform::Claude)
    );
    assert_eq!(new.cache_strategy_for_platform(Platform::Claude), None);
}

#[test]
fn recompilation_does_not_mutate_an_existing_platform_snapshot() {
    let mut routes = RoutesConfig::default();
    let previous = routes.compile();
    routes.route_mut("/cc").platform = Platform::Gemini;
    let current = routes.compile();
    assert!(previous.endpoint_enabled("/cc/v1/models"));
    assert!(!previous.endpoint_enabled_for_platform(Platform::Gemini, "/cc/v1beta/models"));
    assert!(!current.endpoint_enabled("/cc/v1/models"));
    assert!(current.endpoint_enabled_for_platform(Platform::Gemini, "/cc/v1beta/models"));
    assert!(current.endpoint_enabled_for_platform(Platform::Gemini, "/cc/v1/models"));
}
