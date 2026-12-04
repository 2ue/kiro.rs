use super::*;

fn route(value: Value) -> RouteConfig {
    serde_json::from_value(value).unwrap()
}

fn rule(mode: RouteRuleMode, values: &[&str]) -> RouteRule {
    RouteRule {
        mode,
        rules: values.iter().map(|value| (*value).to_string()).collect(),
    }
}

#[test]
fn missing_and_partial_platform_settings_keep_platform_specific_defaults() {
    for value in [
        json!({"prefix":"/cc"}),
        json!({"prefix":"/cc","platforms":{}}),
        json!({"prefix":"/cc","platforms":{"claude":{}}}),
        json!({"prefix":"/cc","platforms":{"gemini":{}}}),
        json!({"prefix":"/cc","platforms":{"claude":{},"gemini":{}}}),
        json!({"prefix":"/cc","platforms":{"claude":{"modelRule":null},"gemini":{"modelRule":null}}}),
    ] {
        let route = route(value);
        assert!(route.enabled_for_platform(Platform::Claude));
        assert!(!route.enabled_for_platform(Platform::Gemini));
        assert_eq!(route.platforms, RoutePlatformsConfig::default());
        assert!(
            serde_json::to_value(route)
                .unwrap()
                .get("platforms")
                .is_none()
        );
    }
    let route = route(
        json!({"prefix":"/cc","platforms":{"claude":{"enabled":false},"gemini":{"enabled":true}}}),
    );
    assert!(!route.enabled_for_platform(Platform::Claude));
    assert!(route.enabled_for_platform(Platform::Gemini));
    let value = serde_json::to_value(&route).unwrap();
    assert_eq!(value["platforms"]["claude"]["enabled"], false);
    assert_eq!(value["platforms"]["gemini"]["enabled"], true);
    assert_eq!(serde_json::from_value::<RouteConfig>(value).unwrap(), route);
}

#[test]
fn platform_settings_reject_unknown_platforms_and_invalid_child_values() {
    for value in [
        json!({"prefix":"/cc","platforms":{"openai":{"enabled":true}}}),
        json!({"prefix":"/cc","platforms":{"Gemini":{"enabled":true}}}),
        json!({"prefix":"/cc","platforms":{"claude":{"enable":false}}}),
        json!({"prefix":"/cc","platforms":{"gemini":{"enable":true}}}),
        json!({"prefix":"/cc","platforms":{"claude":null}}),
        json!({"prefix":"/cc","platforms":{"gemini":null}}),
        json!({"prefix":"/cc","platforms":{"claude":{"enabled":null}}}),
        json!({"prefix":"/cc","platforms":{"gemini":{"enabled":"true"}}}),
        json!({"prefix":"/cc","platforms":null}),
        json!({"prefix":"/cc","platforms":{"gemini":{"modelRule":{"rule":["x"]}}}}),
        json!({"prefix":"/cc","platforms":{"claude":{"modelRule":{"rule":["x"]}}}}),
    ] {
        assert!(
            serde_json::from_value::<RouteConfig>(value.clone()).is_err(),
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
fn platform_model_rule_replaces_the_shared_rule_without_mutating_other_platforms() {
    let mut routes = RoutesConfig::default();
    let shared = rule(RouteRuleMode::AllowList, &["shared-model"]);
    let gemini = rule(RouteRuleMode::DenyList, &["gemini-blocked"]);
    let cc = routes.route_mut("/cc");
    cc.model_rule = shared.clone();
    cc.platforms.gemini.enabled = true;
    cc.platforms.gemini.model_rule = Some(gemini.clone());
    assert_eq!(cc.effective_model_rule(Platform::Claude), &shared);
    assert_eq!(cc.effective_model_rule(Platform::Gemini), &gemini);
    assert_eq!(cc.model_rule, shared);
    let compiled = routes.compile();
    let cc = compiled.match_endpoint("/cc/v1/models").unwrap();
    assert_eq!(cc.for_platform(Platform::Claude).model_rule, shared);
    assert_eq!(cc.for_platform(Platform::Gemini).model_rule, gemini);
    assert!(cc.for_platform(Platform::Claude).enabled);
    assert!(cc.for_platform(Platform::Gemini).enabled);
}

#[test]
fn null_platform_model_rules_fall_back_and_empty_overrides_remain_overrides() {
    let mut configured = route(
        json!({"prefix":"/cc","modelRule":{"mode":"deny_list","rules":["blocked"]},
        "platforms":{"claude":{"modelRule":null},"gemini":{"modelRule":{"mode":"allow_list","rules":[]}}}}),
    );
    assert_eq!(
        configured.effective_model_rule(Platform::Claude),
        &configured.model_rule
    );
    assert_eq!(
        configured.effective_model_rule(Platform::Gemini),
        &rule(RouteRuleMode::AllowList, &[])
    );
    configured.platforms.gemini.model_rule = None;
    assert_eq!(
        configured.effective_model_rule(Platform::Gemini),
        &configured.model_rule
    );
}

#[test]
fn disabling_the_route_overrides_both_platform_switches() {
    let mut routes = RoutesConfig::default();
    let cc = routes.route_mut("/cc");
    cc.enabled = false;
    cc.platforms.gemini.enabled = true;
    let compiled = routes.compile();
    for platform in [Platform::Claude, Platform::Gemini] {
        assert!(
            !compiled
                .match_endpoint("/cc/v1/models")
                .unwrap()
                .for_platform(platform)
                .enabled
        );
        assert!(!compiled.endpoint_enabled_for_platform(platform, "/cc/v1/models"));
    }
}

#[test]
fn endpoint_enablement_requires_exact_route_prefix_and_supported_version_boundaries() {
    let mut routes = RoutesConfig::default();
    routes.route_mut("/dfcache/team");
    for route in &mut routes.routes {
        route.platforms.gemini.enabled = true;
    }
    let compiled = routes.compile();
    for prefix in ["", "/cc", "/ha", "/na", "/dfcache/team"] {
        for suffix in ["/v1", "/v1/", "/v1/models", "/v1/models/a:generateContent"] {
            let endpoint = format!("{prefix}{suffix}");
            for platform in [Platform::Claude, Platform::Gemini] {
                assert!(
                    compiled.endpoint_enabled_for_platform(platform, &endpoint),
                    "{platform:?}: {endpoint}"
                );
            }
            assert_eq!(
                compiled.endpoint_enabled(&endpoint),
                compiled.endpoint_enabled_for_platform(Platform::Claude, &endpoint)
            );
        }
        for suffix in [
            "/v1beta",
            "/v1beta/",
            "/v1beta/models",
            "/v1beta/models/a:generateContent",
        ] {
            let endpoint = format!("{prefix}{suffix}");
            assert!(
                compiled.endpoint_enabled_for_platform(Platform::Gemini, &endpoint),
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
            for platform in [Platform::Claude, Platform::Gemini] {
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
        for platform in [Platform::Claude, Platform::Gemini] {
            assert!(
                !compiled.endpoint_enabled_for_platform(platform, endpoint),
                "{platform:?}: {endpoint}"
            );
        }
    }
}

#[test]
fn explicit_platforms_round_trip_preserves_shared_route_policy_and_compilation() {
    let config = Config::default();
    let routes = config.routes.clone();
    let baseline = routes.compile_with_config(&config);
    let mut changed = routes;
    changed.route_mut("/cc").platforms.gemini.enabled = true;
    changed.route_mut("/cc").platforms.gemini.model_rule =
        Some(rule(RouteRuleMode::AllowList, &["only-gemini"]));
    let round_trip: RoutesConfig =
        serde_json::from_value(serde_json::to_value(&changed).unwrap()).unwrap();
    assert_eq!(round_trip, changed);
    let compiled = round_trip.compile_with_config(&config);
    let old = baseline.match_endpoint("/cc/v1/models").unwrap();
    let new = compiled.match_endpoint("/cc/v1beta/models").unwrap();
    assert_eq!(new.cache_policy, old.cache_policy);
    assert_eq!(new.features, old.features);
    assert_eq!(new.config.prompt_injection, old.config.prompt_injection);
    assert_eq!(new.config.account_rule, old.config.account_rule);
    assert_eq!(
        new.for_platform(Platform::Claude),
        old.for_platform(Platform::Claude)
    );
    assert_eq!(
        new.for_platform(Platform::Gemini).model_rule.rules,
        vec!["only-gemini"]
    );
}

#[test]
fn recompilation_does_not_mutate_an_existing_platform_snapshot() {
    let mut routes = RoutesConfig::default();
    let previous = routes.compile();
    routes.route_mut("/cc").platforms.gemini.enabled = true;
    routes.route_mut("/cc").platforms.claude.enabled = false;
    let current = routes.compile();
    assert!(previous.endpoint_enabled("/cc/v1/models"));
    assert!(!previous.endpoint_enabled_for_platform(Platform::Gemini, "/cc/v1beta/models"));
    assert!(!current.endpoint_enabled("/cc/v1/models"));
    assert!(current.endpoint_enabled_for_platform(Platform::Gemini, "/cc/v1beta/models"));
}
