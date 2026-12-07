use super::*;

fn pool(platform: Platform, model: &str) -> Account {
    let mut pool = crate::dispatch::tests::test_pool("https://example.com", false);
    pool.platform = platform;
    pool.supported_models = vec![model.to_string()];
    pool
}

#[test]
fn gemini_authoritative_and_lightweight_snapshot_matching_agree_on_raw_model_lists() {
    let pool = pool(Platform::Gemini, " models/Foo ");
    let eligibility = crate::accounts::account_eligibility_from_pool(&pool);
    let candidates = vec!["foo".to_string()];
    assert!(account_matches_supported_models_normalized(
        &pool,
        Some(&candidates)
    ));
    assert!(account_eligibility_matches_supported_models(
        &eligibility,
        Some(&candidates)
    ));
    let candidates = vec!["foo-thinking".to_string()];
    assert!(!account_matches_supported_models_normalized(
        &pool,
        Some(&candidates)
    ));
    assert!(!account_eligibility_matches_supported_models(
        &eligibility,
        Some(&candidates)
    ));
}

#[test]
fn route_selection_follows_the_route_platform_and_its_model_rule() {
    let mut config = AccountsConfig::default();
    let gemini_route = config.routes.route_mut("/cc");
    gemini_route.platform = Platform::Gemini;
    gemini_route.model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["models/Foo".into()],
    };
    config.routes.route_mut("/ha").model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["claude-only".into()],
    };
    let foo = vec!["foo".to_string()];
    let claude = vec!["claude-only".to_string()];
    let gemini_call = "/cc/v1beta/models/foo:generateContent";
    assert!(route_account_allowed(
        Platform::Gemini,
        &config,
        1,
        Some(gemini_call),
        Some(&foo)
    ));
    // Gemini 路由不接 Claude 请求，哪怕模型名恰好在规则里。
    for models in [&foo, &claude] {
        assert!(!route_account_allowed(
            Platform::Claude,
            &config,
            1,
            Some("/cc/v1/messages"),
            Some(models)
        ));
    }
    assert!(route_account_allowed(
        Platform::Claude,
        &config,
        1,
        Some("/ha/v1/messages"),
        Some(&claude)
    ));
    assert!(!route_account_allowed(
        Platform::Claude,
        &config,
        1,
        Some("/ha/v1/messages"),
        Some(&foo)
    ));
    // Claude 路由不接 Gemini 请求。
    assert!(!route_account_allowed(
        Platform::Gemini,
        &config,
        1,
        Some("/ha/v1beta/models/foo:generateContent"),
        Some(&foo)
    ));
    config.routes.route_mut("/cc").platform = Platform::Claude;
    assert!(!route_account_allowed(
        Platform::Gemini,
        &config,
        1,
        Some(gemini_call),
        Some(&foo)
    ));
    config.routes.route_mut("/cc").platform = Platform::Gemini;
    config.routes.route_mut("/cc").enabled = false;
    assert!(!route_account_allowed(
        Platform::Gemini,
        &config,
        1,
        Some(gemini_call),
        Some(&foo)
    ));
    config.routes.route_mut("/ha").enabled = false;
    assert!(!route_account_allowed(
        Platform::Claude,
        &config,
        1,
        Some("/ha/v1/messages"),
        Some(&claude)
    ));
}

fn model(id: &str) -> crate::common::contracts::models::CatalogModel {
    crate::common::contracts::models::CatalogModel {
        listed: true,
        id: id.into(),
        created: 0,
        display_name: id.into(),
        max_tokens: 1,
        max_input_tokens: Some(1),
        context_window: Some(1),
    }
}

#[test]
fn model_directory_filtering_uses_platform_pools_and_exact_gemini_models() {
    let mut route = crate::config::routes::RouteConfig::new("/cc");
    route.platform = Platform::Gemini;
    route.model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["foo".into()],
    };
    let mut claude = pool(Platform::Claude, "foo");
    claude.id = 1;
    let mut gemini = pool(Platform::Gemini, "models/Foo");
    gemini.id = 2;
    let eligibility = [
        crate::accounts::account_eligibility_from_pool(&claude),
        crate::accounts::account_eligibility_from_pool(&gemini),
    ];
    let filtered = crate::dispatch::filter_models_for_route(
        Platform::Gemini,
        &route,
        "/cc/v1beta/models",
        vec![model("foo"), model("foo-thinking"), model("bar")],
        &eligibility,
    );
    assert_eq!(
        filtered
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>(),
        vec!["foo"]
    );
    assert!(
        crate::dispatch::filter_models_for_route(
            Platform::Gemini,
            &route,
            "/cc/v1beta/models",
            vec![model("foo")],
            &eligibility[..1]
        )
        .is_empty()
    );
    // 同名模型在 Claude 账号上也有，但 Gemini 路由的模型目录不向 Claude 平台开放。
    assert!(
        crate::dispatch::filter_models_for_route(
            Platform::Claude,
            &route,
            "/cc/v1/models",
            vec![model("foo")],
            &eligibility
        )
        .is_empty()
    );
    route.enabled = false;
    assert!(
        crate::dispatch::filter_models_for_route(
            Platform::Gemini,
            &route,
            "/cc/v1beta/models",
            vec![model("foo")],
            &eligibility
        )
        .is_empty()
    );
}
