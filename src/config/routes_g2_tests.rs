//! 路由的平台由前缀决定（Gemini 路由在 `/gemini` 命名空间下），以及旧形态读入时的迁移：
//! 按平台各一个入口开关的 `platforms`，和写在 Claude 形态前缀上的 `platform: gemini`。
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

fn prefixes(routes: &RoutesConfig) -> Vec<(&str, Platform, bool)> {
    routes
        .routes
        .iter()
        .map(|route| (route.prefix.as_str(), route.platform, route.enabled))
        .collect()
}

#[test]
fn the_prefix_namespace_decides_the_platform() {
    assert_eq!(platform_route_namespace(Platform::Claude), None);
    assert_eq!(
        platform_route_namespace(Platform::Gemini).as_deref(),
        Some("/gemini")
    );
    for prefix in [
        "/gemini",
        "/gemini/",
        "gemini",
        "/gemini/team",
        "/gemini/cc",
        // 请求路径也按同一规则归属。
        "/gemini/v1beta/models",
        "/gemini/team/v1/models/x:generateContent",
    ] {
        assert_eq!(
            platform_for_route_prefix(prefix),
            Platform::Gemini,
            "{prefix}"
        );
    }
    for prefix in [
        "",
        "/",
        "/cc",
        "/ha",
        "/na",
        "/dfcache/team",
        "/dfcache/gemini",
        // 命名空间必须是完整的一段。
        "/geminix",
        "/gemini-team",
        "/Gemini",
        "/claude",
        "/claude/cc",
        "/v1beta/models",
    ] {
        assert_eq!(
            platform_for_route_prefix(prefix),
            Platform::Claude,
            "{prefix}"
        );
    }
}

#[test]
fn public_addresses_always_start_with_the_platform() {
    for (prefix, public) in [
        ("", "/claude"),
        ("/", "/claude"),
        ("/cc", "/claude/cc"),
        ("/ha", "/claude/ha"),
        ("/na", "/claude/na"),
        ("/dfcache/team", "/claude/team"),
        ("/dfcache/team-a.b_c", "/claude/team-a.b_c"),
        ("/dfcache/gemini", "/claude/gemini"),
        ("/gemini", "/gemini"),
        ("/gemini/cc", "/gemini/cc"),
        ("/gemini/team", "/gemini/team"),
    ] {
        assert_eq!(public_route_prefix(prefix), public, "{prefix}");
        // 对外前缀换算回来就是路由键，接口路径原样带着。
        let key = normalize_route_prefix(prefix);
        for suffix in ["/v1/models", "/v1/messages?beta=true"] {
            assert_eq!(
                internal_route_path(&format!("{public}{suffix}")),
                Some(format!("{key}{suffix}")),
                "{public}{suffix}"
            );
        }
    }
}

#[test]
fn claude_addresses_map_to_internal_route_keys() {
    for (public, internal) in [
        ("/claude/v1/messages", "/v1/messages"),
        (
            "/claude/v1/messages/count_tokens",
            "/v1/messages/count_tokens",
        ),
        ("/claude/v1/models", "/v1/models"),
        ("/claude/api/hello", "/api/hello"),
        ("/claude/cc/v1/messages", "/cc/v1/messages"),
        ("/claude/ha/v1/models/claude-x", "/ha/v1/models/claude-x"),
        ("/claude/na/api/hello", "/na/api/hello"),
        ("/claude/team/v1/messages", "/dfcache/team/v1/messages"),
        (
            "/claude/team-a.b_c/api/hello",
            "/dfcache/team-a.b_c/api/hello",
        ),
        // 发到 Claude 路由的 Gemini 协议路径也换算，由内层按 Gemini 的格式返回 404。
        (
            "/claude/v1beta/models/x:generateContent",
            "/v1beta/models/x:generateContent",
        ),
        ("/claude/cc/v1beta/models", "/cc/v1beta/models"),
        ("/claude", "/"),
        ("/claude/", "/"),
        // 只有路由名没有接口路径：换算后由内层返回 404。
        ("/claude/cc", "/cc"),
        ("/claude/team", "/dfcache/team"),
    ] {
        assert_eq!(
            internal_route_path(public).as_deref(),
            Some(internal),
            "{public}"
        );
    }
    // 其它平台的路由键就在自己的命名空间里，内外一致。
    for path in [
        "/gemini/v1beta/models",
        "/gemini/v1/models",
        "/gemini/cc/v1beta/models/gemini-x:generateContent",
        "/gemini",
        "/gemini/cc/v1/messages",
    ] {
        assert_eq!(internal_route_path(path).as_deref(), Some(path), "{path}");
    }
}

#[test]
fn addresses_without_a_platform_prefix_are_not_resolved() {
    for path in [
        "/v1/messages",
        "/cc/v1/messages",
        "/ha/v1/models",
        "/na/api/hello",
        "/dfcache/team/v1/messages",
        "/v1beta/models",
        "/cc/v1beta/models/x:generateContent",
        "/api/hello",
        "/",
        "",
        // 平台前缀必须是完整的一段，区分大小写。
        "/claudex/v1/messages",
        "/claude-cc/v1/messages",
        "/geminix/v1beta/models",
        "/Claude/v1/messages",
        "/openai/v1/chat/completions",
    ] {
        assert_eq!(internal_route_path(path), None, "{path}");
    }
}

#[test]
fn custom_claude_routes_named_like_builtin_addresses_are_shadowed() {
    for prefix in [
        "/dfcache/cc",
        "/dfcache/ha",
        "/dfcache/na",
        "/dfcache/v1",
        "/dfcache/v1beta",
        "/dfcache/api",
    ] {
        assert!(route_name_shadowed_in_public_address(prefix), "{prefix}");
        // 它的对外前缀换算回来到不了这条路由。
        let public = format!("{}/v1/messages", public_route_prefix(prefix));
        assert_ne!(
            internal_route_path(&public),
            Some(format!("{prefix}/v1/messages"))
        );
    }
    for prefix in [
        "",
        "/cc",
        "/ha",
        "/na",
        "/dfcache/team",
        "/dfcache/claude",
        "/dfcache/gemini",
        "/dfcache/ccx",
        "/gemini",
        "/gemini/cc",
        "/gemini/api",
    ] {
        assert!(!route_name_shadowed_in_public_address(prefix), "{prefix}");
    }
}

#[test]
fn namespace_prefixes_are_validated_like_custom_route_names() {
    for (input, normalized) in [
        ("/gemini", "/gemini"),
        ("/gemini/", "/gemini"),
        ("gemini", "/gemini"),
        ("/gemini/team", "/gemini/team"),
        ("/gemini/team/", "/gemini/team"),
        ("/gemini/cc", "/gemini/cc"),
        ("/gemini/a.b_c-1", "/gemini/a.b_c-1"),
        ("/gemini/v1x", "/gemini/v1x"),
        // 与自定义路由一样，名字统一成小写。
        ("/gemini/Team", "/gemini/team"),
    ] {
        assert_eq!(validate_route_prefix(input).unwrap(), normalized, "{input}");
    }
    let longest = format!("/gemini/{}", "a".repeat(64));
    assert_eq!(validate_route_prefix(&longest).unwrap(), longest);
    for input in [
        // 接口路径的第一段不能当路由名：/gemini/v1beta/... 是默认路由的接口。
        "/gemini/v1".to_string(),
        "/gemini/v1beta".to_string(),
        "/gemini/V1".to_string(),
        "/gemini/a/b".to_string(),
        "/gemini/a b".to_string(),
        "/gemini/..".to_string(),
        format!("/gemini/{}", "a".repeat(65)),
        // 不在任何命名空间里，也不是 Claude 的自定义路由形态。
        "/geminix".to_string(),
        "/claude/cc".to_string(),
    ] {
        assert!(validate_route_prefix(&input).is_err(), "{input}");
    }
}

#[test]
fn routes_take_their_platform_from_the_prefix() {
    // 引入 Gemini 之前的配置没有 platform 字段：读入就是 Claude 路由，写出时也不带这个字段。
    let claude = only(json!({"prefix":"/cc"}));
    assert_eq!(claude.platform, Platform::Claude);
    assert!(claude.enabled_for_platform(Platform::Claude));
    assert!(!claude.enabled_for_platform(Platform::Gemini));
    let serialized = serde_json::to_value(&claude).unwrap();
    assert!(serialized.get("platform").is_none());
    assert!(serialized.get("platforms").is_none());
    assert_eq!(only(json!({"prefix":"/cc","platform":"claude"})), claude);

    // 命名空间下的路由不用写 platform，写了也必须与前缀一致。
    let gemini = only(json!({"prefix":"/gemini/g"}));
    assert_eq!(gemini.platform, Platform::Gemini);
    assert!(gemini.enabled_for_platform(Platform::Gemini));
    assert!(!gemini.enabled_for_platform(Platform::Claude));
    let serialized = serde_json::to_value(&gemini).unwrap();
    assert_eq!(serialized["platform"], "gemini");
    assert_eq!(only(serialized), gemini);
    assert_eq!(
        only(json!({"prefix":"/gemini/g","platform":"gemini"})),
        gemini
    );
    assert_eq!(only(json!({"prefix":"/gemini"})).platform, Platform::Gemini);
    assert_eq!(RouteConfig::new("/gemini/g").platform, Platform::Gemini);
    assert_eq!(RouteConfig::new("/dfcache/g").platform, Platform::Claude);
    assert!(
        serde_json::from_value::<RoutesConfig>(json!([{"prefix":"/gemini/g","platform":"claude"}]))
            .is_err(),
        "命名空间下的路由不能声明成别的平台"
    );

    let stopped = only(json!({"prefix":"/gemini/g","enabled":false}));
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
fn validation_rejects_a_platform_that_disagrees_with_the_prefix() {
    // 代码里直接改字段也过不了校验：平台只能由前缀决定。
    let mut routes = RoutesConfig::default();
    routes.route_mut("/cc").platform = Platform::Gemini;
    let error = routes.validate().unwrap_err();
    assert!(error.contains("/gemini"), "{error}");

    let mut routes = RoutesConfig::default();
    routes.route_mut("/gemini/team").platform = Platform::Claude;
    let error = routes.validate().unwrap_err();
    assert!(error.contains("/gemini/team"), "{error}");

    let mut routes = RoutesConfig::default();
    routes.route_mut("/gemini");
    routes.route_mut("/gemini/team");
    routes.route_mut("/dfcache/team");
    routes.assign_route_ids().validate().unwrap();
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
fn legacy_custom_route_with_only_gemini_enabled_moves_into_the_namespace() {
    let inherited = only(json!({"id":9,"prefix":"/dfcache/g","name":"g",
        "modelRule":{"mode":"deny_list","rules":["blocked"]},
        "cachePolicy":{"cacheType":"prefix_tool"},
        "platforms":{"claude":{"enabled":false},"gemini":{"enabled":true,"modelRule":null}}}));
    assert_eq!(inherited.platform, Platform::Gemini);
    assert_eq!(inherited.prefix, "/gemini/g");
    // 整条挪过去：id、名称、策略都不变。
    assert_eq!(inherited.id, 9);
    assert_eq!(inherited.name, "g");
    assert!(inherited.enabled);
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
    assert_eq!(replaced.prefix, "/gemini/g");
    assert_eq!(replaced.model_rule, rule(RouteRuleMode::AllowList, &[]));
    let serialized = serde_json::to_value(&replaced).unwrap();
    assert_eq!(serialized["platform"], "gemini");
    assert!(serialized.get("platforms").is_none());
}

#[test]
fn legacy_builtin_route_with_only_gemini_enabled_keeps_a_stopped_claude_route() {
    // 内置前缀不能删：原前缀留为停用的 Claude 路由（原来它的 Claude 入口就是 404），Gemini 入口拆到命名空间下。
    for (prefix, sibling) in [("/cc", "/gemini/cc"), ("", "/gemini")] {
        let migrated = routes(json!([{"id":3,"prefix":prefix,"name":"only gemini",
            "modelRule":{"mode":"deny_list","rules":["blocked"]},
            "platforms":{"claude":{"enabled":false,
                    "modelRule":{"mode":"allow_list","rules":["claude-only"]}},
                "gemini":{"enabled":true}}}]));
        assert_eq!(
            prefixes(&migrated),
            vec![
                (prefix, Platform::Claude, false),
                (sibling, Platform::Gemini, true)
            ]
        );
        assert_eq!(find(&migrated, prefix).id, 3);
        let gemini = find(&migrated, sibling);
        assert_eq!(gemini.id, 0);
        assert_eq!(gemini.name, "only gemini (Gemini)");
        assert_eq!(
            gemini.model_rule,
            rule(RouteRuleMode::DenyList, &["blocked"])
        );
    }
}

#[test]
fn legacy_switches_with_both_disabled_keep_a_stopped_claude_route() {
    let route = only(json!({"prefix":"/cc","enabled":true,
        "platforms":{"claude":{"enabled":false},"gemini":{"enabled":false}}}));
    assert_eq!(route.platform, Platform::Claude);
    assert!(!route.enabled, "原来所有入口都是 404，迁移后路由停用");
}

#[test]
fn legacy_dual_platform_route_keeps_claude_and_splits_a_gemini_route_into_the_namespace() {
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
        prefixes(&migrated),
        vec![
            ("/cc", Platform::Claude, true),
            ("", Platform::Claude, true),
            ("/dfcache/team", Platform::Claude, true),
            ("/ha", Platform::Claude, true),
            ("/gemini/cc", Platform::Gemini, true),
            ("/gemini", Platform::Gemini, true),
            ("/gemini/team", Platform::Gemini, true),
        ]
    );
    let claude = find(&migrated, "/cc");
    let gemini = find(&migrated, "/gemini/cc");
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
    // 原路由没有名称时，拆出的路由用新前缀做名称。
    assert_eq!(find(&migrated, "/gemini").name, "/gemini");
    assert_eq!(find(&migrated, "/gemini/team").name, "/gemini/team");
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
fn namespaced_prefix_avoids_existing_routes_reserved_names_and_respects_name_length() {
    let migrated = routes(json!([
        {"prefix":"/cc","platforms":{"gemini":{"enabled":true}}},
        {"prefix":"/gemini/cc"},
        {"prefix":"/gemini/cc-2"}
    ]));
    assert_eq!(find(&migrated, "/gemini/cc-3").platform, Platform::Gemini);
    assert_eq!(migrated.routes.len(), 4);

    // 根路由拆出的默认前缀被占用时。
    let migrated = routes(json!([
        {"prefix":"","platforms":{"gemini":{"enabled":true}}},
        {"prefix":"/gemini"}
    ]));
    assert_eq!(
        find(&migrated, "/gemini/default-2").platform,
        Platform::Gemini
    );

    // 名字撞上接口路径的第一段。
    for name in RESERVED_ROUTE_NAMES {
        let moved = only(json!({"prefix":format!("/dfcache/{name}"),
            "platforms":{"claude":{"enabled":false},"gemini":{"enabled":true}}}));
        assert_eq!(moved.prefix, format!("/gemini/{name}-2"));
        assert_eq!(validate_route_prefix(&moved.prefix).unwrap(), moved.prefix);
    }

    // 名字已经到长度上限：不重名时原样保留，重名时截短后加序号，结果仍然合法。
    let long = "a".repeat(64);
    let moved = only(json!({"prefix":format!("/dfcache/{long}"),
        "platforms":{"claude":{"enabled":false},"gemini":{"enabled":true}}}));
    assert_eq!(moved.prefix, format!("/gemini/{long}"));
    let migrated = routes(json!([
        {"prefix":format!("/dfcache/{long}"),"platforms":{"gemini":{"enabled":true}}},
        {"prefix":format!("/gemini/{long}")}
    ]));
    let sibling = migrated
        .routes
        .iter()
        .find(|route| route.platform == Platform::Gemini && !route.prefix.ends_with(&long))
        .unwrap();
    assert_eq!(
        validate_route_prefix(&sibling.prefix).unwrap(),
        sibling.prefix
    );
}

#[test]
fn a_gemini_platform_written_on_a_claude_style_prefix_moves_into_the_namespace() {
    // 命名空间之前的单平台写法：platform 写在 Claude 形态的前缀上。
    let mut values = vec![
        json!({"id":5,"prefix":"/dfcache/g","name":"g","platform":"gemini",
            "modelRule":{"mode":"allow_list","rules":["gemini-2.5-pro"]}}),
        json!({"id":2,"prefix":"/cc","name":"cc","platform":"gemini"}),
    ];
    assert!(migrate_legacy_route_platforms(&mut values).unwrap());
    let migrated = routes(Value::Array(values.clone()));
    assert_eq!(
        prefixes(&migrated),
        vec![
            ("/gemini/g", Platform::Gemini, true),
            ("/cc", Platform::Claude, false),
            ("/gemini/cc", Platform::Gemini, true),
        ]
    );
    let moved = find(&migrated, "/gemini/g");
    assert_eq!(moved.id, 5);
    assert_eq!(moved.name, "g");
    assert_eq!(
        moved.model_rule,
        rule(RouteRuleMode::AllowList, &["gemini-2.5-pro"])
    );
    assert_eq!(find(&migrated, "/cc").id, 2);
    assert_eq!(find(&migrated, "/gemini/cc").id, 0);
    // 再转一遍不再变化。
    let before = values.clone();
    assert!(!migrate_legacy_route_platforms(&mut values).unwrap());
    assert_eq!(values, before);
}

#[test]
fn explicit_platform_wins_over_leftover_legacy_switches() {
    let mut values = vec![json!({"prefix":"/gemini/g","platform":"gemini",
        "platforms":{"claude":{"enabled":true},"gemini":{"enabled":true}}})];
    assert!(migrate_legacy_route_platforms(&mut values).unwrap());
    assert_eq!(values.len(), 1, "平台已经由前缀确定，不再拆分");
    assert!(values[0].get("platforms").is_none());
    assert_eq!(values[0]["platform"], "gemini");
    assert_eq!(values[0]["prefix"], "/gemini/g");
    // 命名空间下的路由不看旧开关，即使没有写 platform。
    let mut values = vec![json!({"prefix":"/gemini/g",
        "platforms":{"claude":{"enabled":true},"gemini":{"enabled":false}}})];
    assert!(migrate_legacy_route_platforms(&mut values).unwrap());
    assert_eq!(values, vec![json!({"prefix":"/gemini/g"})]);
    // 没有旧形态时不动，返回 false。
    let before = values.clone();
    assert!(!migrate_legacy_route_platforms(&mut values).unwrap());
    assert_eq!(values, before);
    let mut plain = vec![
        json!({"prefix":"/cc"}),
        json!({"prefix":"/ha","enabled":false}),
        json!({"prefix":"/gemini","platform":"gemini"}),
        json!({"prefix":"/gemini/team"}),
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
fn legacy_detection_only_matches_the_old_shapes() {
    assert!(has_legacy_route_platforms(
        &json!({"routes":[{"prefix":"/cc"},{"prefix":"/ha","platforms":{}}]})
    ));
    // platform 与前缀所属的平台不一致，也是需要回写的旧形态。
    assert!(has_legacy_route_platforms(
        &json!({"routes":[{"prefix":"/cc"},{"prefix":"/dfcache/g","platform":"gemini"}]})
    ));
    for routes in [
        json!([{"prefix":"/cc"},{"prefix":"/gemini/g","platform":"gemini"}]),
        json!([{"prefix":"/cc","platform":"claude"},{"prefix":"/gemini"}]),
        json!([{"prefix":""},{"prefix":"/dfcache/team"}]),
    ] {
        assert!(
            !has_legacy_route_platforms(&json!({"routes": routes.clone()})),
            "{routes}"
        );
    }
    assert!(!has_legacy_route_platforms(&json!({})));
    assert!(!has_legacy_route_platforms(
        &serde_json::to_value(Config::default()).unwrap()
    ));
}

#[test]
fn disabling_the_route_disables_its_platform_entry() {
    let mut routes = RoutesConfig::default();
    routes.route_mut("/gemini/cc").enabled = false;
    let compiled = routes.compile();
    let route = compiled.match_endpoint("/gemini/cc/v1/models").unwrap();
    assert_eq!(route.platform(), Platform::Gemini);
    for platform in Platform::ALL {
        assert!(!route.enabled_for_platform(platform));
        assert!(!compiled.endpoint_enabled_for_platform(platform, "/gemini/cc/v1/models"));
        assert!(!compiled.endpoint_enabled_for_platform(platform, "/gemini/cc/v1beta/models"));
    }
}

#[test]
fn endpoint_enablement_follows_route_platform_prefix_and_version_boundaries() {
    let mut routes = RoutesConfig::default();
    routes.route_mut("/dfcache/team");
    routes.route_mut("/gemini");
    routes.route_mut("/gemini/g");
    let compiled = routes.compile();
    for (prefix, platform) in [
        ("", Platform::Claude),
        ("/cc", Platform::Claude),
        ("/na", Platform::Claude),
        ("/ha", Platform::Claude),
        ("/dfcache/team", Platform::Claude),
        ("/gemini", Platform::Gemini),
        ("/gemini/g", Platform::Gemini),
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
            // v1beta 只有 Gemini 协议使用：只在 Gemini 路由上可用。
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
        // 没有配的 Gemini 路由名会落到默认路由 /gemini 上，但剩下的路径不是接口路径。
        "/gemini/missing/v1beta/models",
        "/gemini/g-other/v1/models",
        "/gemini-other/v1beta/models",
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
fn a_gemini_route_compiles_like_a_claude_route_with_the_same_settings() {
    let config = Config::default();
    let mut routes = config.routes.clone();
    for prefix in ["/dfcache/twin", "/gemini/twin"] {
        let route = routes.route_mut(prefix);
        route.cache_policy.cache_type = Some(PromptCacheStrategyType::BoundedHighCache);
        route.account_rule = rule(RouteRuleMode::AllowList, &["3"]);
    }
    routes.route_mut("/gemini/twin").model_rule = rule(RouteRuleMode::AllowList, &["only-gemini"]);
    let round_trip: RoutesConfig =
        serde_json::from_value(serde_json::to_value(&routes).unwrap()).unwrap();
    assert_eq!(round_trip, routes);
    let compiled = round_trip.compile_with_config(&config);
    let claude = compiled.match_endpoint("/dfcache/twin/v1/models").unwrap();
    let gemini = compiled
        .match_endpoint("/gemini/twin/v1beta/models")
        .unwrap();
    assert_eq!(claude.platform(), Platform::Claude);
    assert_eq!(gemini.platform(), Platform::Gemini);
    assert_eq!(gemini.cache_policy.policy, claude.cache_policy.policy);
    assert_eq!(gemini.features, claude.features);
    assert_eq!(gemini.config.account_rule, claude.config.account_rule);
    assert_eq!(gemini.config.model_rule.rules, vec!["only-gemini"]);
    assert_eq!(
        gemini.cache_strategy_for_platform(Platform::Gemini),
        claude.cache_strategy_for_platform(Platform::Claude)
    );
    assert_eq!(gemini.cache_strategy_for_platform(Platform::Claude), None);
    assert_eq!(claude.cache_strategy_for_platform(Platform::Gemini), None);
}

#[test]
fn recompilation_does_not_mutate_an_existing_platform_snapshot() {
    let mut routes = RoutesConfig::default();
    let previous = routes.compile();
    routes.route_mut("/gemini/cc");
    let current = routes.compile();
    assert!(previous.endpoint_enabled("/cc/v1/models"));
    assert!(!previous.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/cc/v1beta/models"));
    // 加一条 Gemini 路由不影响同名的 Claude 路由。
    assert!(current.endpoint_enabled("/cc/v1/models"));
    assert!(!current.endpoint_enabled_for_platform(Platform::Gemini, "/cc/v1beta/models"));
    assert!(current.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/cc/v1beta/models"));
    assert!(current.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/cc/v1/models"));
    assert!(!current.endpoint_enabled("/gemini/cc/v1/models"));
}
