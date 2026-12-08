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
    let gemini_route = config.routes.route_mut("/gemini/cc");
    gemini_route.model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["models/Foo".into()],
    };
    config.routes.route_mut("/claude/ha").model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["claude-only".into()],
    };
    let foo = vec!["foo".to_string()];
    let claude = vec!["claude-only".to_string()];
    let gemini_call = "/gemini/cc/v1beta/models/foo:generateContent";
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
            Some("/gemini/cc/v1/messages"),
            Some(models)
        ));
    }
    assert!(route_account_allowed(
        Platform::Claude,
        &config,
        1,
        Some("/claude/ha/v1/messages"),
        Some(&claude)
    ));
    assert!(!route_account_allowed(
        Platform::Claude,
        &config,
        1,
        Some("/claude/ha/v1/messages"),
        Some(&foo)
    ));
    // Claude 路由不接 Gemini 请求。
    assert!(!route_account_allowed(
        Platform::Gemini,
        &config,
        1,
        Some("/claude/ha/v1beta/models/foo:generateContent"),
        Some(&foo)
    ));
    // 同名的 Claude 路由 /claude/cc 与 Gemini 路由 /gemini/cc 互不相干。
    assert!(!route_account_allowed(
        Platform::Gemini,
        &config,
        1,
        Some("/claude/cc/v1beta/models/foo:generateContent"),
        Some(&foo)
    ));
    config.routes.route_mut("/gemini/cc").enabled = false;
    assert!(!route_account_allowed(
        Platform::Gemini,
        &config,
        1,
        Some(gemini_call),
        Some(&foo)
    ));
    config.routes.route_mut("/claude/ha").enabled = false;
    assert!(!route_account_allowed(
        Platform::Claude,
        &config,
        1,
        Some("/claude/ha/v1/messages"),
        Some(&claude)
    ));
}

fn entry(
    platform: Platform,
    id: &str,
    listed: bool,
) -> crate::common::contracts::models::ModelCapabilityItem {
    crate::common::contracts::models::ModelCapabilityItem {
        platform,
        listed,
        model: id.into(),
        display_name: id.into(),
        description: None,
        max_input_tokens: Some(1),
        max_output_tokens: Some(1),
        supports_prompt_caching: None,
        supported_input_types: vec!["TEXT".into()],
        source: Some("manual".into()),
    }
}

fn mapping_rule(source: &str, target: &str) -> ModelMappingRule {
    ModelMappingRule {
        enabled: true,
        source: source.into(),
        target: target.into(),
        kind: Default::default(),
        note: None,
    }
}

fn global_mapping(rules: Vec<ModelMappingRule>) -> crate::config::ModelMappingConfig {
    crate::config::ModelMappingConfig {
        enabled: true,
        rules,
    }
}

fn listed_ids(
    platform: Platform,
    route: &crate::config::routes::RouteConfig,
    endpoint: &str,
    catalog: &[crate::common::contracts::models::ModelCapabilityItem],
    mapping: &crate::config::ModelMappingConfig,
    pools: &[Account],
) -> Vec<String> {
    let eligibility = pools
        .iter()
        .map(crate::accounts::account_eligibility_from_pool)
        .collect::<Vec<_>>();
    crate::dispatch::route_listed_models(
        crate::platform::adapter(platform),
        route,
        endpoint,
        catalog,
        mapping,
        &eligibility,
    )
    .into_iter()
    .map(|model| model.id)
    .collect()
}

const CLAUDE_MODELS: &str = "/claude/cc/v1/models";

fn claude_route() -> crate::config::routes::RouteConfig {
    crate::config::routes::RouteConfig::new("/claude/cc")
}

fn claude_catalog(ids: &[&str]) -> Vec<crate::common::contracts::models::ModelCapabilityItem> {
    ids.iter()
        .map(|id| entry(Platform::Claude, id, true))
        .collect()
}

#[test]
fn model_directory_filtering_uses_platform_pools_and_exact_gemini_models() {
    let mut route = crate::config::routes::RouteConfig::new("/gemini/cc");
    route.model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["foo".into()],
    };
    let mut claude = pool(Platform::Claude, "foo");
    claude.id = 1;
    let mut gemini = pool(Platform::Gemini, "models/Foo");
    gemini.id = 2;
    let pools = [claude, gemini];
    let catalog = |platform| {
        vec![
            entry(platform, "foo", true),
            entry(platform, "foo-thinking", true),
            entry(platform, "bar", true),
        ]
    };
    let no_mapping = crate::config::ModelMappingConfig::default();
    assert_eq!(
        listed_ids(
            Platform::Gemini,
            &route,
            "/gemini/cc/v1beta/models",
            &catalog(Platform::Gemini),
            &no_mapping,
            &pools,
        ),
        vec!["foo"]
    );
    assert!(
        listed_ids(
            Platform::Gemini,
            &route,
            "/gemini/cc/v1beta/models",
            &catalog(Platform::Gemini),
            &no_mapping,
            &pools[..1],
        )
        .is_empty()
    );
    // 同名模型在 Claude 账号上也有，但 Gemini 路由的模型目录不向 Claude 平台开放。
    assert!(
        listed_ids(
            Platform::Claude,
            &route,
            "/gemini/cc/v1/models",
            &catalog(Platform::Claude),
            &no_mapping,
            &pools,
        )
        .is_empty()
    );
    route.enabled = false;
    assert!(
        listed_ids(
            Platform::Gemini,
            &route,
            "/gemini/cc/v1beta/models",
            &catalog(Platform::Gemini),
            &no_mapping,
            &pools,
        )
        .is_empty()
    );
}

/// 清单里的模型只有在某个账号按自己的映射能承接时才列出；关掉“列出”的不列。
#[test]
fn listing_shows_listed_entries_that_some_account_can_take() {
    let mut catalog = claude_catalog(&["claude-opus-5", "claude-opus-5-5", "claude-sonnet-5"]);
    catalog.push(entry(Platform::Claude, "claude-haiku-5-5", false));
    let no_mapping = crate::config::ModelMappingConfig::default();

    // 账号名单只有 opus-5-5，没有映射：只能列出 opus-5-5。
    let plain = pool(Platform::Claude, "claude-opus-5-5");
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            std::slice::from_ref(&plain),
        ),
        vec!["claude-opus-5-5"]
    );

    // 同一个账号写了 opus-5 -> opus-5-5：opus-5 也对外显示。
    let mut mapped = plain.clone();
    mapped.model_mapping_rules = vec![mapping_rule("claude-opus-5", "claude-opus-5-5")];
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            std::slice::from_ref(&mapped),
        ),
        vec!["claude-opus-5", "claude-opus-5-5"]
    );

    // 名单为空的账号什么都能接：清单里开了“列出”的全部列出，关掉的仍然不列。
    let mut open = plain.clone();
    open.supported_models.clear();
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            std::slice::from_ref(&open),
        ),
        vec!["claude-opus-5", "claude-opus-5-5", "claude-sonnet-5"]
    );

    // 没有账号、账号停用、路由不允许这个账号：都列不出来。
    assert!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            &[],
        )
        .is_empty()
    );
    let mut disabled = open.clone();
    disabled.enabled = false;
    assert!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            std::slice::from_ref(&disabled),
        )
        .is_empty()
    );
    let mut other_accounts_only = claude_route();
    other_accounts_only.account_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["999".into()],
    };
    assert!(
        listed_ids(
            Platform::Claude,
            &other_accounts_only,
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            std::slice::from_ref(&open),
        )
        .is_empty()
    );
}

/// 全局映射把 opus-5 换成 opus-5-5：跟随全局映射的账号让 opus-5 显示出来，不跟随的不行。
#[test]
fn listing_follows_the_global_mapping_through_the_account_mapping_mode() {
    let catalog = claude_catalog(&["claude-opus-5", "claude-opus-5-5"]);
    let mapping = global_mapping(vec![mapping_rule("claude-opus-5", "Claude-Opus-5-5")]);
    let base = pool(Platform::Claude, "claude-opus-5-5");
    for (mode, expected) in [
        (
            ModelMappingMode::ProcessedMapping,
            vec!["claude-opus-5", "claude-opus-5-5"],
        ),
        (
            ModelMappingMode::DirectMapping,
            vec!["claude-opus-5", "claude-opus-5-5"],
        ),
        (
            ModelMappingMode::PassthroughMapping,
            vec!["claude-opus-5-5"],
        ),
        (ModelMappingMode::Passthrough, vec!["claude-opus-5-5"]),
    ] {
        let mut account = base.clone();
        account.model_mapping_mode = mode;
        assert_eq!(
            listed_ids(
                Platform::Claude,
                &claude_route(),
                CLAUDE_MODELS,
                &catalog,
                &mapping,
                std::slice::from_ref(&account),
            ),
            expected,
            "{mode:?}"
        );
    }
}

#[test]
fn listing_applies_the_route_model_rule_to_the_requested_name() {
    let catalog = claude_catalog(&["claude-opus-5", "claude-opus-5-5", "claude-sonnet-5"]);
    let mut open = pool(Platform::Claude, "unused");
    open.supported_models.clear();
    let mut route = claude_route();
    route.model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec!["claude-opus-*".into()],
    };
    let no_mapping = crate::config::ModelMappingConfig::default();
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &route,
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            std::slice::from_ref(&open),
        ),
        vec!["claude-opus-5", "claude-opus-5-5"]
    );
    // 路由规则看的是请求原名：sonnet-5 被全局映射到 opus-5-5 也不会因此通过 opus 规则。
    let mapping = global_mapping(vec![mapping_rule("claude-sonnet-5", "claude-opus-5-5")]);
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &route,
            CLAUDE_MODELS,
            &catalog,
            &mapping,
            std::slice::from_ref(&open),
        ),
        vec!["claude-opus-5", "claude-opus-5-5"]
    );
    route.model_rule = crate::config::routes::RouteRule {
        mode: RouteRuleMode::DenyList,
        rules: vec!["claude-opus-5".into()],
    };
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &route,
            CLAUDE_MODELS,
            &catalog,
            &no_mapping,
            std::slice::from_ref(&open),
        ),
        vec!["claude-opus-5-5", "claude-sonnet-5"]
    );
}

/// 清单为空时平台不限制模型，列表改成账号和映射里明确写出来的名字。
#[test]
fn empty_catalog_lists_the_names_declared_by_accounts_and_mappings() {
    let no_mapping = crate::config::ModelMappingConfig::default();
    let mut listed_account = pool(Platform::Claude, "claude-opus-5-5");
    listed_account.id = 1;
    listed_account.supported_models = vec!["Claude-Opus-5-5".into(), "provider-custom".into()];
    listed_account.model_mapping_rules = vec![
        mapping_rule("claude-opus-5", "claude-opus-5-5"),
        // 目标不在名单里的规则：来源名接不了，不显示。
        mapping_rule("claude-sonnet-5", "not-in-the-list"),
    ];
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &[],
            &no_mapping,
            std::slice::from_ref(&listed_account),
        ),
        vec!["claude-opus-5", "claude-opus-5-5", "provider-custom"]
    );

    // 只有名单为空（什么都接）的账号：没有可列的名字。
    let mut open = pool(Platform::Claude, "unused");
    open.id = 2;
    open.supported_models.clear();
    assert!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &[],
            &no_mapping,
            std::slice::from_ref(&open),
        )
        .is_empty()
    );

    // 黑名单里的名字是“不接的”，不算声明；全局映射的来源名算，由什么都接的账号承接。
    let mut denying = pool(Platform::Claude, "claude-fable-5");
    denying.id = 3;
    denying.model_filter_mode = crate::common::contracts::models::ModelFilterMode::Denylist;
    let mapping = global_mapping(vec![mapping_rule("opus", "claude-opus-5-5")]);
    assert_eq!(
        listed_ids(
            Platform::Claude,
            &claude_route(),
            CLAUDE_MODELS,
            &[],
            &mapping,
            &[denying, open.clone()],
        ),
        vec!["opus"]
    );

    // 内置模型表里有的名字带上内置的能力信息，其余只有名字。
    let eligibility = [crate::accounts::account_eligibility_from_pool(
        &listed_account,
    )];
    let models = crate::dispatch::route_listed_models(
        crate::platform::adapter(Platform::Claude),
        &claude_route(),
        CLAUDE_MODELS,
        &[],
        &no_mapping,
        &eligibility,
    );
    let opus = models
        .iter()
        .find(|model| model.id == "claude-opus-5-5")
        .unwrap();
    assert_eq!(opus.max_tokens, 128_000);
    assert_eq!(opus.display_name, "Claude Opus 5.5");
    let custom = models
        .iter()
        .find(|model| model.id == "provider-custom")
        .unwrap();
    assert_eq!(custom.display_name, "provider-custom");
    assert_eq!(custom.max_input_tokens, None);
}
