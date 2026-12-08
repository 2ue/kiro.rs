//! 路由键就是地址前缀，一律以平台开头（`/claude`、`/claude/{name}`、`/gemini`、`/gemini/{name}`），
//! 路由的平台由前缀决定。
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

#[test]
fn the_prefix_namespace_decides_the_platform() {
    assert_eq!(platform_route_namespace(Platform::Claude), "/claude");
    assert_eq!(platform_route_namespace(Platform::Gemini), "/gemini");
    for (platform, prefixes) in [
        (
            Platform::Claude,
            [
                "/claude",
                "/claude/",
                "claude",
                "/claude/team",
                "/claude/cc",
                // 请求路径也按同一规则归属。
                "/claude/v1/messages",
                "/claude/team/v1/models/claude-x",
            ],
        ),
        (
            Platform::Gemini,
            [
                "/gemini",
                "/gemini/",
                "gemini",
                "/gemini/team",
                "/gemini/cc",
                "/gemini/v1beta/models",
                "/gemini/team/v1/models/x:generateContent",
            ],
        ),
    ] {
        for prefix in prefixes {
            assert_eq!(
                platform_for_route_prefix(prefix),
                Some(platform),
                "{prefix}"
            );
        }
    }
    for prefix in [
        // 不带平台的写法不属于任何平台。
        "",
        "/",
        "/cc",
        "/ha",
        "/na",
        "/dfcache/team",
        "/dfcache/gemini",
        "/v1/messages",
        "/v1beta/models",
        "/api/hello",
        // 命名空间必须是完整的一段，区分大小写。
        "/geminix",
        "/gemini-team",
        "/Gemini",
        "/claudex/v1/messages",
        "/claude-cc",
        "/Claude/cc",
        "/openai/v1/chat/completions",
    ] {
        assert_eq!(platform_for_route_prefix(prefix), None, "{prefix}");
    }
}

#[test]
fn every_platform_has_a_default_route_and_named_routes() {
    for platform in Platform::ALL {
        let ns = platform_route_namespace(platform);
        for (input, normalized) in [
            (ns.clone(), ns.clone()),
            (format!("{ns}/"), ns.clone()),
            (ns.trim_start_matches('/').to_string(), ns.clone()),
            (format!("{ns}/team"), format!("{ns}/team")),
            (format!("{ns}/team/"), format!("{ns}/team")),
            (format!("{ns}/cc"), format!("{ns}/cc")),
            (format!("{ns}/a.b_c-1"), format!("{ns}/a.b_c-1")),
            (format!("{ns}/v1x"), format!("{ns}/v1x")),
            // 路由名可以和平台同名，只是个名字。
            (format!("{ns}/claude"), format!("{ns}/claude")),
            (format!("{ns}/gemini"), format!("{ns}/gemini")),
            // 名字统一成小写。
            (format!("{ns}/Team"), format!("{ns}/team")),
        ] {
            assert_eq!(
                validate_route_prefix(&input).unwrap(),
                normalized,
                "{input}"
            );
        }
        let longest = format!("{ns}/{}", "a".repeat(64));
        assert_eq!(validate_route_prefix(&longest).unwrap(), longest);
        for input in [
            // 接口路径的第一段不能当路由名：/{平台}/v1/... 是默认路由的接口。
            format!("{ns}/v1"),
            format!("{ns}/v1beta"),
            format!("{ns}/api"),
            format!("{ns}/V1"),
            format!("{ns}/a/b"),
            format!("{ns}/a b"),
            format!("{ns}/.."),
            format!("{ns}/{}", "a".repeat(65)),
        ] {
            assert!(validate_route_prefix(&input).is_err(), "{input}");
        }
    }
    // 不带平台的写法、只是长得像平台的第一段，都不是有效的路由键。
    for input in [
        "",
        "/",
        "/v1",
        "/cc",
        "/ha",
        "/na",
        "/team",
        "/dfcache/team",
        "/geminix",
        "/claudex/cc",
        "/Claude/cc",
    ] {
        let error = validate_route_prefix(input).unwrap_err();
        assert!(error.contains("必须以平台开头"), "{input}: {error}");
        assert!(error.contains("/claude、/gemini"), "{input}: {error}");
    }
}

#[test]
fn routes_take_their_platform_from_the_prefix() {
    // Claude 路由写出时不带 platform 字段。
    let claude = only(json!({"prefix":"/claude/cc"}));
    assert_eq!(claude.platform, Platform::Claude);
    assert!(claude.enabled_for_platform(Platform::Claude));
    assert!(!claude.enabled_for_platform(Platform::Gemini));
    let serialized = serde_json::to_value(&claude).unwrap();
    assert!(serialized.get("platform").is_none());
    assert!(serialized.get("platforms").is_none());
    assert_eq!(
        only(json!({"prefix":"/claude/cc","platform":"claude"})),
        claude
    );

    // platform 不用写，写了也必须与前缀一致。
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
    assert_eq!(only(json!({"prefix":"/claude"})).platform, Platform::Claude);
    assert_eq!(RouteConfig::new("/gemini/g").platform, Platform::Gemini);
    assert_eq!(RouteConfig::new("/claude/g").platform, Platform::Claude);
    // 名字相同、平台不同的是两条路由。
    assert_eq!(
        RouteConfig::new("/claude/gemini").platform,
        Platform::Claude
    );
    assert_eq!(
        RouteConfig::new("/gemini/claude").platform,
        Platform::Gemini
    );
    for (prefix, platform) in [("/gemini/g", "claude"), ("/claude/g", "gemini")] {
        assert!(
            serde_json::from_value::<RoutesConfig>(json!([{"prefix":prefix,"platform":platform}]))
                .is_err(),
            "{prefix} 不能声明成 {platform}"
        );
    }

    let stopped = only(json!({"prefix":"/gemini/g","enabled":false}));
    for platform in Platform::ALL {
        assert!(!stopped.enabled_for_platform(platform));
    }
    for value in [json!("openai"), json!("Gemini"), json!(null), json!(1)] {
        assert!(
            serde_json::from_value::<RoutesConfig>(
                json!([{"prefix":"/claude/cc","platform":value.clone()}])
            )
            .is_err(),
            "{value}"
        );
    }
}

/// 不带平台的旧路由键不做自动转换：能读进来，但过不了校验，报错指向迁移文档。
#[test]
fn route_keys_without_a_platform_fail_validation_and_point_to_the_migration_doc() {
    for prefix in ["", "/v1", "/cc", "/ha", "/na", "/dfcache/team"] {
        let mut routes = RoutesConfig::default();
        routes.routes.push(only(json!({"prefix": prefix})));
        let error = routes.validate().unwrap_err();
        assert!(
            error.contains("docs/platform-refactor/08-平台维度.md 第 10 节"),
            "{prefix:?}: {error}"
        );
    }
    // 整份旧配置（根路由的键是空串）同样过不了校验，不会被悄悄补成另一套路由。
    let legacy = routes(json!([
        {"id":1,"prefix":""},
        {"id":2,"prefix":"/cc"},
        {"id":3,"prefix":"/ha"},
        {"id":4,"prefix":"/na"},
        {"id":5,"prefix":"/dfcache/team"}
    ]));
    assert!(legacy.clone().validate().is_err());
    assert!(legacy.with_builtin_path_defaults().validate().is_err());
}

#[test]
fn validation_rejects_a_platform_that_disagrees_with_the_prefix() {
    // 代码里直接改字段也过不了校验：平台只能由前缀决定。
    let mut routes = RoutesConfig::default();
    routes.route_mut("/claude/cc").platform = Platform::Gemini;
    let error = routes.validate().unwrap_err();
    assert!(error.contains("/gemini"), "{error}");

    let mut routes = RoutesConfig::default();
    routes.route_mut("/gemini/team").platform = Platform::Claude;
    let error = routes.validate().unwrap_err();
    assert!(error.contains("/gemini/team"), "{error}");

    let mut routes = RoutesConfig::default();
    routes.route_mut("/gemini");
    routes.route_mut("/gemini/team");
    routes.route_mut("/claude/team");
    routes.assign_route_ids().validate().unwrap();
}

#[test]
fn default_routes_are_the_four_claude_routes_and_serialize_without_a_platform_field() {
    let routes = RoutesConfig::default();
    assert_eq!(
        routes
            .routes
            .iter()
            .map(|route| (route.id, route.prefix.as_str(), route.name.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1, "/claude", "/claude"),
            (2, "/claude/cc", "/claude/cc"),
            (3, "/claude/ha", "/claude/ha"),
            (4, "/claude/na", "/claude/na"),
        ]
    );
    assert_eq!(DEFAULT_ROUTE_PREFIX, "/claude");
    for route in &routes.routes {
        assert!(is_builtin_route_prefix(&route.prefix));
        assert_eq!(route.platform, Platform::Claude);
    }
    // Gemini 的默认路由不是内置的，按需新建。
    assert!(!is_builtin_route_prefix("/gemini"));
    routes.validate().unwrap();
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
    routes.route_mut("/claude/team");
    routes.route_mut("/gemini");
    routes.route_mut("/gemini/g");
    let compiled = routes.compile();
    for (prefix, platform) in [
        ("/claude", Platform::Claude),
        ("/claude/cc", Platform::Claude),
        ("/claude/na", Platform::Claude),
        ("/claude/ha", Platform::Claude),
        ("/claude/team", Platform::Claude),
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
            "/sub/v1/models",
            "/v2/models",
            "/v1?key=fixture",
            // 版本段后面又是保留名：那是把保留名当路由名用的地址，不是接口。
            "/v1/v1/models",
            "/v1/v1beta/models",
            "/v1/api/hello",
            "/v1beta/v1beta/models",
            "/v1beta/v1/models",
            "/api/v1/models",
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
        // 不带平台的地址不属于任何路由。
        "/v1/models",
        "/v1beta/models",
        "/cc/v1/models",
        "/dfcache/team/v1/models",
        "/missing/v1/models",
        // 没有配的路由名会落到该平台的默认路由上，但剩下的路径不是接口路径。
        "/claude/missing/v1/models",
        "/claude/cc-other/v1/models",
        "/claude/team-other/v1/models",
        "/gemini/missing/v1beta/models",
        "/gemini/g-other/v1/models",
        "/gemini-other/v1beta/models",
        "/claude-other/v1/models",
        "claude/v1/models",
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

/// 没有配 Gemini 默认路由时，/gemini 下的地址不属于任何路由；命名路由不受影响。
#[test]
fn a_platform_without_a_default_route_only_serves_its_named_routes() {
    let mut routes = RoutesConfig::default();
    routes.route_mut("/gemini/g");
    let compiled = routes.compile();
    assert!(compiled.match_endpoint("/gemini/v1beta/models").is_none());
    assert!(!compiled.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/v1beta/models"));
    assert!(compiled.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/g/v1beta/models"));
    assert!(
        !compiled.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/other/v1beta/models")
    );
}

#[test]
fn a_gemini_route_compiles_like_a_claude_route_with_the_same_settings() {
    let config = Config::default();
    let mut routes = config.routes.clone();
    for prefix in ["/claude/twin", "/gemini/twin"] {
        let route = routes.route_mut(prefix);
        route.cache_policy.cache_type = Some(PromptCacheStrategyType::BoundedHighCache);
        route.account_rule = rule(RouteRuleMode::AllowList, &["3"]);
    }
    routes.route_mut("/gemini/twin").model_rule = rule(RouteRuleMode::AllowList, &["only-gemini"]);
    let round_trip: RoutesConfig =
        serde_json::from_value(serde_json::to_value(&routes).unwrap()).unwrap();
    assert_eq!(round_trip, routes);
    let compiled = round_trip.compile_with_config(&config);
    let claude = compiled.match_endpoint("/claude/twin/v1/models").unwrap();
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
    assert!(previous.endpoint_enabled("/claude/cc/v1/models"));
    assert!(!previous.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/cc/v1beta/models"));
    // 加一条 Gemini 路由不影响同名的 Claude 路由。
    assert!(current.endpoint_enabled("/claude/cc/v1/models"));
    assert!(!current.endpoint_enabled_for_platform(Platform::Gemini, "/claude/cc/v1beta/models"));
    assert!(current.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/cc/v1beta/models"));
    assert!(current.endpoint_enabled_for_platform(Platform::Gemini, "/gemini/cc/v1/models"));
    assert!(!current.endpoint_enabled("/gemini/cc/v1/models"));
}

/// 账号路由规则写的是路由键，与请求所在的路由完全一致才匹配：默认路由的规则不会连带匹配同平台的命名路由。
#[test]
fn account_route_rules_match_the_exact_route_key() {
    use super::super::{route_policy_allows, route_rule_matches};
    for (rule, endpoint, expected) in [
        ("/claude", "/claude/v1/messages", true),
        ("/claude", "/claude/v1/messages/count_tokens", true),
        ("/claude", "/claude/v1", true),
        ("/claude", "/claude", true),
        ("/claude/", "/claude/v1/messages", true),
        ("claude", "/claude/v1/messages", true),
        ("/Claude", "/claude/v1/messages", true),
        ("/claude", "/claude/cc/v1/messages", false),
        ("/claude", "/claude/team/v1/messages", false),
        ("/claude", "/claudex/v1/messages", false),
        ("/claude", "/gemini/v1beta/models/x:generateContent", false),
        ("/claude/cc", "/claude/cc/v1/messages", true),
        ("/claude/cc", "/claude/cc", true),
        ("/claude/cc", "/claude/v1/messages", false),
        ("/claude/cc", "/claude/ccx/v1/messages", false),
        ("/claude/cc", "/claude/cc/sub/v1/messages", false),
        ("/claude/cc", "/gemini/cc/v1beta/models", false),
        ("/gemini", "/gemini/v1beta/models/x:generateContent", true),
        ("/gemini", "/gemini/v1/models", true),
        ("/gemini", "/gemini/cc/v1beta/models", false),
        (
            "/gemini/cc",
            "/gemini/cc/v1beta/models/x:streamGenerateContent",
            true,
        ),
        ("/gemini/cc", "/gemini/v1beta/models", false),
        // 版本段必须是完整的一段。
        ("/gemini", "/gemini/v1betamax/models", false),
        ("/claude", "/claude/v1x/messages", false),
        // 不带平台的旧规则什么都不匹配。
        ("/cc", "/claude/cc/v1/messages", false),
        ("/v1", "/claude/v1/messages", false),
        ("/dfcache/team", "/claude/team/v1/messages", false),
        ("*", "/claude/cc/v1/messages", true),
        ("*", "/gemini/v1beta/models", true),
        ("", "/claude/v1/messages", false),
    ] {
        assert_eq!(
            route_rule_matches(rule, endpoint),
            expected,
            "{rule:?} vs {endpoint}"
        );
    }
    let rules = vec!["/claude".to_string(), "/gemini/cc".to_string()];
    for (endpoint, in_rules) in [
        ("/claude/v1/messages", true),
        ("/claude/cc/v1/messages", false),
        ("/gemini/cc/v1beta/models", true),
        ("/gemini/v1beta/models", false),
    ] {
        assert!(route_policy_allows(
            RouteRuleMode::AllowAll,
            &rules,
            endpoint
        ));
        assert_eq!(
            route_policy_allows(RouteRuleMode::AllowList, &rules, endpoint),
            in_rules,
            "{endpoint}"
        );
        assert_eq!(
            route_policy_allows(RouteRuleMode::DenyList, &rules, endpoint),
            !in_rules,
            "{endpoint}"
        );
    }
}
