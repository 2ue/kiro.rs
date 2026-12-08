use super::*;

fn package() -> (ConfigPackage, Config) {
    let mut config = Config::default();
    config.set_request_api_keys(vec!["g1-transfer-request-key"]);
    let package = package_from_rows(
        json!({
            "runtimeConfig": config,
            "accounts": [],
            "routeScenarios": [],
            "modelPricing": [],
            "manualModels": []
        }),
        true,
    )
    .unwrap();
    (package, config)
}

fn price(platform: &str) -> Value {
    json!({
        "platform": platform,
        "model": "shared-model",
        "inputCostPerToken": 0.000001,
        "outputCostPerToken": 0.000002,
        "cacheCreationInputTokenCost": 0,
        "cacheCreation1hInputTokenCost": 0,
        "cacheReadInputTokenCost": 0.0000001,
        "source": "manual",
        "sourceUrl": ""
    })
}

fn model(platform: &str) -> Value {
    json!({
        "platform": platform,
        "model": "shared-model",
        "displayName": "Shared",
        "description": null,
        "maxInputTokens": 200000,
        "maxOutputTokens": 64000,
        "supportsPromptCaching": true,
        "supportedInputTypes": ["TEXT"],
        "source": "manual"
    })
}

#[test]
fn g2_package_scenarios_share_route_model_rule_validation_and_store_normalized_values() {
    let (mut package, config) = package();
    let mut routes = config.routes.clone();
    let route = routes.route_mut("/gemini/cc");
    route.model_rule = crate::config::routes::RouteRule {
        mode: crate::config::RouteRuleMode::AllowList,
        rules: vec![" models/Foo* ".into(), "foo*".into()],
    };
    package.route_scenarios =
        vec![json!({"name":"G2 scenario","content":{"routes":routes,"externalAccounts":[]}})];
    normalize_package(&mut package).unwrap();
    let routes: crate::config::routes::RoutesConfig =
        serde_json::from_value(package.route_scenarios[0]["content"]["routes"].clone()).unwrap();
    assert_eq!(
        routes
            .match_endpoint("/gemini/cc/v1/models")
            .unwrap()
            .model_rule
            .rules,
        vec!["foo*"]
    );
    validate_package(&package, &config).unwrap();
    for invalid_rule in ["foo*bar", "tunedModels/foo", "bad model"] {
        let mut changed = package.clone();
        let routes = changed.route_scenarios[0]["content"]["routes"]
            .as_array_mut()
            .unwrap();
        let route = routes
            .iter_mut()
            .find(|route| route["prefix"] == "/gemini/cc")
            .unwrap();
        route["modelRule"]["rules"] = json!([invalid_rule]);
        assert!(normalize_package(&mut changed).is_err(), "{invalid_rule}");
        assert!(
            validate_package(&changed, &config).is_err(),
            "{invalid_rule}"
        );
    }
}

/// 旧配置包里的路由还带着按平台入口（`platforms`）：导入时 Gemini 入口拆到 `/gemini` 命名空间下，
/// 运行配置和场景都一样。
#[test]
fn package_with_legacy_route_platform_entries_imports_as_single_platform_routes() {
    use crate::platform::Platform;
    let (mut package, config) = package();
    let mut legacy_routes = serde_json::to_value(&config.routes).unwrap();
    for route in legacy_routes.as_array_mut().unwrap() {
        if route["prefix"] == "/cc" {
            route["platforms"] = json!({"claude": {"enabled": true},
                "gemini": {"enabled": true,
                    "modelRule": {"mode": "allow_list", "rules": ["models/Gemini-X"]}}});
        }
        if route["prefix"] == "/ha" {
            route["platforms"] = json!({"claude": {"enabled": false}, "gemini": {"enabled": true}});
        }
    }
    package.runtime_config["routes"] = legacy_routes.clone();
    package.route_scenarios = vec![json!({"name": "legacy scenario",
        "content": {"routes": legacy_routes, "externalAccounts": []}})];

    let imported = validate_package(&package, &config).unwrap();
    let route = |prefix: &str| {
        imported
            .routes
            .routes
            .iter()
            .find(|route| route.prefix == prefix)
            .unwrap_or_else(|| panic!("导入结果里没有路由 {prefix}"))
    };
    assert_eq!(route("").platform, Platform::Claude);
    assert_eq!(route("/cc").platform, Platform::Claude);
    // 内置路由只开了 Gemini：原前缀留为停用的 Claude 路由，Gemini 入口在 /gemini/ha。
    assert_eq!(route("/ha").platform, Platform::Claude);
    assert!(!route("/ha").enabled);
    assert_eq!(route("/gemini/ha").platform, Platform::Gemini);
    assert!(route("/gemini/ha").enabled);
    let split = route("/gemini/cc");
    assert_eq!(split.platform, Platform::Gemini);
    assert_eq!(split.model_rule.rules, vec!["gemini-x"]);
    assert!(split.id > 0 && split.id != route("/cc").id);
    assert_eq!(
        split.cache_policy.cache_type,
        route("/cc").cache_policy.cache_type
    );
    let serialized = serde_json::to_value(&imported.routes).unwrap();
    assert!(
        serialized
            .as_array()
            .unwrap()
            .iter()
            .all(|route| route.get("platforms").is_none())
    );

    // 场景里的路由同样转换，并以新形态写回包里。
    normalize_package(&mut package).unwrap();
    let scenario_routes = package.route_scenarios[0]["content"]["routes"]
        .as_array()
        .unwrap();
    assert!(
        scenario_routes
            .iter()
            .all(|route| route.get("platforms").is_none())
    );
    let scenario_route = |prefix: &str| {
        scenario_routes
            .iter()
            .find(|route| route["prefix"] == prefix)
            .unwrap_or_else(|| panic!("场景里没有路由 {prefix}"))
    };
    assert!(scenario_route("/cc").get("platform").is_none());
    assert!(scenario_route("/ha").get("platform").is_none());
    assert_eq!(scenario_route("/ha")["enabled"], false);
    assert_eq!(scenario_route("/gemini/ha")["platform"], "gemini");
    assert_eq!(scenario_route("/gemini/cc")["platform"], "gemini");
    assert_eq!(
        scenario_route("/gemini/cc")["modelRule"]["rules"],
        json!(["gemini-x"])
    );
    // 转换后的包再导一次结果不变。
    validate_package(&package, &config).unwrap();
    let before = package.route_scenarios.clone();
    normalize_package(&mut package).unwrap();
    assert_eq!(package.route_scenarios, before);
}

#[test]
fn v1_default_count_tracks_only_missing_platform_entries() {
    let (mut package, _) = package();
    package.format_version = 1;
    package.accounts = vec![
        json!({"name":"legacy"}),
        json!({"name":"explicit","platform":"claude"}),
    ];
    package.model_pricing = vec![price("claude")];
    package.model_pricing[0]
        .as_object_mut()
        .unwrap()
        .remove("platform");
    package.manual_models = vec![model("claude")];
    package.manual_models[0]
        .as_object_mut()
        .unwrap()
        .remove("platform");
    let defaulted = normalize_package(&mut package).unwrap();
    assert_eq!(defaulted, 3);
    let report = TransferReport {
        dry_run: true,
        unchanged: 0,
        defaulted_claude_entries: defaulted,
        changes: Vec::new(),
    };
    assert_eq!(json!(report)["defaultedClaudeEntries"], 3);
    assert!(
        package
            .accounts
            .iter()
            .all(|item| item["platform"] == "claude")
    );
    assert_eq!(package.model_pricing[0]["platform"], "claude");
    assert_eq!(package.manual_models[0]["platform"], "claude");
    assert_eq!(normalize_package(&mut package).unwrap(), 0);
}

#[test]
fn v2_same_named_models_and_prices_keep_separate_platform_keys() {
    let (mut package, config) = package();
    package.model_pricing = vec![price("claude"), price("gemini")];
    package.manual_models = vec![model("claude"), model("gemini")];
    assert_eq!(normalize_package(&mut package).unwrap(), 0);
    validate_package(&package, &config).unwrap();
    let restored: ConfigPackage = serde_json::from_value(json!(&package)).unwrap();
    assert_eq!(restored.format_version, 2);
    let unchanged = compare_packages(&package, &restored, true).unwrap();
    assert!(unchanged.changes.is_empty());
    assert_eq!(unchanged.unchanged, 6);
    let mut changed = restored;
    changed.model_pricing[1]["inputCostPerToken"] = json!(0.000003);
    let changes = compare_packages(&package, &changed, true).unwrap().changes;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].natural_key, "gemini:shared-model");
    assert_eq!(changes[0].action, "overwrite");
    changed.model_pricing.push(changed.model_pricing[1].clone());
    assert!(compare_packages(&package, &changed, true).is_err());
}

#[test]
fn v2_catalog_keys_match_memory_normalization() {
    let (mut package, config) = package();
    for alias in [
        "models/Shared-Model",
        "SHARED-MODEL",
        " shared-model ",
        "models/",
    ] {
        package.model_pricing = vec![price("gemini")];
        package.model_pricing[0]["model"] = json!(alias);
        assert!(validate_package(&package, &config).is_err());
        package.model_pricing.clear();
        package.manual_models = vec![model("gemini")];
        package.manual_models[0]["model"] = json!(alias);
        assert!(validate_package(&package, &config).is_err());
        package.manual_models.clear();
    }
    package.model_pricing = vec![price("gemini"), price("gemini")];
    package.model_pricing[1]["model"] = json!("models/SHARED-MODEL");
    assert!(compare_packages(&package, &package, true).is_err());
    assert!(validate_package(&package, &config).is_err());
}

#[test]
fn v2_rejects_missing_unknown_platform_and_invalid_account_combinations() {
    let (mut package, config) = package();
    package.model_pricing = vec![price("gemini")];
    package.model_pricing[0]
        .as_object_mut()
        .unwrap()
        .remove("platform");
    assert!(normalize_package(&mut package).is_err());
    package.model_pricing[0]["platform"] = json!("unsupported");
    assert!(normalize_package(&mut package).is_err());
    package.model_pricing.clear();
    package.accounts = vec![json!({
        "id": 1, "platform":"gemini", "name":"gemini", "baseUrl":"https://example.com",
        "apiKey":"account-secret", "headerProfile":"generic", "appendBetaQuery":false
    })];
    validate_package(&package, &config).unwrap();
    package.accounts[0]["authType"] = json!("bearer");
    validate_package(&package, &config).unwrap();
    package.accounts[0]["headerProfile"] = json!("claude_code_mimic");
    assert!(validate_package(&package, &config).is_err());
    package.accounts[0]["headerProfile"] = json!("generic");
    package.accounts[0]["appendBetaQuery"] = json!(true);
    assert!(validate_package(&package, &config).is_err());
}

#[test]
fn preview_refuses_changing_an_existing_account_platform() {
    let (mut current, _) = package();
    current.accounts = vec![json!({"id":1,"name":"stable-name","platform":"claude"})];
    let mut next = current.clone();
    next.accounts[0]["platform"] = json!("gemini");
    assert!(compare_packages(&current, &next, true).is_err());
}

#[test]
fn gemini_import_rejects_cache_write_prices_and_invalid_tiers() {
    let (mut package, config) = package();
    package.model_pricing = vec![price("gemini")];
    package.model_pricing[0]["tierThresholdTokens"] = json!(200000);
    package.model_pricing[0]["inputCostPerTokenAboveThreshold"] = json!(0.000002);
    validate_package(&package, &config).unwrap();
    package.model_pricing[0]["cacheCreation1hInputTokenCost"] = json!(0.000002);
    assert!(validate_package(&package, &config).is_err());
    package.model_pricing[0]["cacheCreation1hInputTokenCost"] = json!(0);
    package.model_pricing[0]["tierThresholdTokens"] = json!(0);
    assert!(validate_package(&package, &config).is_err());
    package.model_pricing[0]
        .as_object_mut()
        .unwrap()
        .remove("tierThresholdTokens");
    assert!(validate_package(&package, &config).is_err());
}

#[test]
fn export_sorts_models_and_prices_by_platform_then_model() {
    let (_, config) = package();
    let exported = package_from_rows(
        json!({
            "runtimeConfig": config,
            "accounts": [], "routeScenarios": [],
            "modelPricing": [
                {"platform":"gemini","model":"a"},
                {"platform":"claude","model":"z"},
                {"platform":"claude","model":"a"}
            ],
            "manualModels": [
                {"platform":"gemini","model":"a"},
                {"platform":"claude","model":"z"},
                {"platform":"claude","model":"a"}
            ]
        }),
        true,
    )
    .unwrap();
    for items in [&exported.model_pricing, &exported.manual_models] {
        let keys: Vec<_> = items
            .iter()
            .map(|item| {
                (
                    item["platform"].as_str().unwrap(),
                    item["model"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            keys,
            vec![("claude", "a"), ("claude", "z"), ("gemini", "a")]
        );
    }
}

#[test]
fn omitted_account_auth_compares_as_platform_default_without_overriding_explicit_bearer() {
    let (mut current, config) = package();
    current.accounts = vec![json!({
        "id": 1, "platform":"gemini", "name":"gemini", "baseUrl":"https://example.com",
        "apiKey":"account-secret", "authType":"x_goog_api_key", "headerProfile":"generic", "appendBetaQuery":false
    })];
    let mut omitted = current.clone();
    omitted.accounts[0]
        .as_object_mut()
        .unwrap()
        .remove("authType");
    validate_package(&omitted, &config).unwrap();
    assert!(
        compare_packages(&current, &omitted, true)
            .unwrap()
            .changes
            .is_empty()
    );
    omitted.accounts[0]["authType"] = json!("bearer");
    validate_package(&omitted, &config).unwrap();
    let changes = compare_packages(&current, &omitted, true).unwrap().changes;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, "account");
    assert_eq!(changes[0].action, "overwrite");
}
