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

/// 升级前导出的配置包里路由键不带平台：导入时不做转换，校验报错并指向迁移文档；运行配置里的路由与场景里的
/// 路由都一样。迁移后重新导出的包可以导入。
#[test]
fn package_with_route_keys_without_a_platform_is_rejected() {
    let (mut runtime_only, config) = package();
    let (mut scenario_only, _) = package();
    let (mut current, _) = package();
    let current_routes = serde_json::to_value(&config.routes).unwrap();
    let mut old_routes = current_routes.clone();
    for route in old_routes.as_array_mut().unwrap() {
        let key = route["prefix"].as_str().unwrap().to_string();
        route["prefix"] = json!(key.strip_prefix("/claude").unwrap());
    }
    assert_eq!(
        old_routes
            .as_array()
            .unwrap()
            .iter()
            .map(|route| route["prefix"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["", "/cc", "/ha", "/na"]
    );

    runtime_only.runtime_config["routes"] = old_routes.clone();
    scenario_only.route_scenarios = vec![json!({"name": "old scenario",
        "content": {"routes": old_routes, "externalAccounts": []}})];
    for (label, mut old_package) in [
        ("runtimeConfig", runtime_only),
        ("routeScenarios", scenario_only),
    ] {
        let error = validate_package(&old_package, &config)
            .unwrap_err()
            .to_string();
        assert!(error.contains("必须以平台开头"), "{label}: {error}");
        assert!(error.contains("第 10 节"), "{label}: {error}");
        // 归一化也不会把旧路由键改成别的写法。
        let _ = normalize_package(&mut old_package);
        assert!(validate_package(&old_package, &config).is_err(), "{label}");
    }

    // 当前写法的包（含场景）正常导入，路由的平台由路由键决定。
    let mut with_gemini = current_routes;
    with_gemini.as_array_mut().unwrap().push(json!({
        "id": 9, "prefix": "/gemini/team", "name": "team",
        "cachePolicy": {"cacheType": "no_cache"},
        "modelRule": {"mode": "allow_list", "rules": ["models/Gemini-X"]}
    }));
    current.runtime_config["routes"] = with_gemini.clone();
    current.route_scenarios = vec![json!({"name": "current scenario",
        "content": {"routes": with_gemini, "externalAccounts": []}})];
    let imported = validate_package(&current, &config).unwrap();
    let team = imported
        .routes
        .routes
        .iter()
        .find(|route| route.prefix == "/gemini/team")
        .unwrap();
    assert_eq!(team.platform, crate::platform::Platform::Gemini);
    assert_eq!(team.model_rule.rules, vec!["gemini-x"]);
    assert!(
        imported
            .routes
            .routes
            .iter()
            .filter(|route| route.prefix != "/gemini/team")
            .all(|route| route.platform == crate::platform::Platform::Claude)
    );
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
