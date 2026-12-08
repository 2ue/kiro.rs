use super::*;
use crate::config::RouteRuleMode;
use crate::config::routes::RouteRule;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn rule(source: &str, target: &str) -> ModelMappingRule {
    ModelMappingRule {
        enabled: true,
        source: source.into(),
        target: target.into(),
        kind: Default::default(),
        note: None,
    }
}

const NO_MAPPING: AccountModelMapping<'static> = AccountModelMapping {
    mode: ModelMappingMode::Passthrough,
    rules: &[],
    require_match: false,
};

fn mapping(mode: ModelMappingMode, rules: &[ModelMappingRule]) -> AccountModelMapping<'_> {
    AccountModelMapping {
        mode,
        rules,
        require_match: false,
    }
}

/// 账号没有映射时，`candidates` 就是请求里的模型名。
fn allowed(platform: Platform, mode: ModelFilterMode, listed: &[&str], requested: &str) -> bool {
    account_model_filter_allows_for_platform(
        platform,
        mode,
        &strings(listed),
        Some(&normalize_account_support_candidates_for_platform(
            platform,
            [requested],
        )),
        NO_MAPPING,
    )
}

fn allowed_with(
    mode: ModelFilterMode,
    listed: &[&str],
    names: &[&str],
    mapping: AccountModelMapping<'_>,
) -> bool {
    account_model_filter_allows_for_platform(
        Platform::Claude,
        mode,
        &strings(listed),
        Some(&normalize_account_support_candidates_for_platform(
            Platform::Claude,
            names.iter().copied(),
        )),
        mapping,
    )
}

#[test]
fn candidates_keep_request_order_and_never_grow_variants() {
    assert_eq!(
        normalize_account_support_candidates_for_platform(
            Platform::Claude,
            [" Claude-Opus-5 ", "claude-opus-5-5"]
        ),
        strings(&["claude-opus-5", "claude-opus-5-5"])
    );
    // 请求原名和全局映射后的名字相同，只留一项。
    assert_eq!(
        normalize_account_support_candidates_for_platform(
            Platform::Claude,
            ["claude-opus-5", "CLAUDE-OPUS-5", " "]
        ),
        strings(&["claude-opus-5"])
    );
    for model in [
        "claude-sonnet-4-6-thinking",
        "claude-sonnet-4-6[1m]",
        "claude-haiku-4-5-20251001",
        "claude-haiku-4-5",
        "sonnet",
        "opus",
        "anthropic/claude-opus-5",
        "claude-sonnet-4.5",
    ] {
        assert_eq!(
            normalize_account_support_candidates_for_platform(Platform::Claude, [model]),
            strings(&[model]),
            "{model} 只应该得到它自己"
        );
    }
    assert_eq!(
        normalize_account_support_candidates_for_platform(
            Platform::Gemini,
            [" models/Foo ", "Foo", "foo", " "]
        ),
        strings(&["foo"])
    );
    // `models/` 前缀只有 Gemini 去掉。
    assert_eq!(
        normalize_account_support_candidates_for_platform(Platform::Claude, ["models/Foo"]),
        strings(&["models/foo"])
    );
}

#[test]
fn empty_account_list_accepts_every_model() {
    for platform in Platform::ALL {
        for mode in [ModelFilterMode::Allowlist, ModelFilterMode::Denylist] {
            assert!(allowed(platform, mode, &[], "anything-at-all"));
            assert!(account_model_filter_allows_for_platform(
                platform,
                mode,
                &[],
                None,
                NO_MAPPING
            ));
        }
    }
}

#[test]
fn requests_without_a_model_are_only_blocked_by_a_non_empty_allowlist() {
    let listed = strings(&["foo"]);
    let no_names: &[String] = &[];
    for platform in Platform::ALL {
        for candidates in [None, Some(no_names)] {
            assert!(!account_model_filter_allows_for_platform(
                platform,
                ModelFilterMode::Allowlist,
                &listed,
                candidates,
                NO_MAPPING
            ));
            assert!(account_model_filter_allows_for_platform(
                platform,
                ModelFilterMode::Denylist,
                &listed,
                candidates,
                NO_MAPPING
            ));
        }
    }
}

#[test]
fn allowlist_matches_the_exact_name_only() {
    let listed = ["claude-opus-5-5", "claude-haiku-4-5-20251001"];
    for requested in [
        "claude-opus-5-5",
        " Claude-Opus-5-5 ",
        "claude-haiku-4-5-20251001",
    ] {
        assert!(
            allowed(
                Platform::Claude,
                ModelFilterMode::Allowlist,
                &listed,
                requested
            ),
            "{requested} 在名单里"
        );
    }
}

/// 旧版会自动放行的写法：带日期与不带日期互换、`-thinking`、`[1m]`、短别名、去掉 `claude-`
/// 的写法、`anthropic/` 前缀、点号版本、同族其它版本。现在都是不同的名字。
#[test]
fn allowlist_never_converts_between_spellings() {
    for (listed, requested) in [
        ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
        ("claude-haiku-4-5", "claude-haiku-4-5-20251001"),
        ("claude-sonnet-4-20250514", "claude-sonnet-4"),
        ("claude-3-5-haiku-20241022", "claude-3-5-haiku"),
        ("claude-opus-5", "claude-opus-5-thinking"),
        ("claude-opus-5-thinking", "claude-opus-5"),
        ("claude-opus-5", "claude-opus-5[1m]"),
        ("claude-opus-5[1m]", "claude-opus-5"),
        ("claude-opus-5", "claude-opus-5[1m]-thinking"),
        ("claude-opus-5", "claude-opus-5-thinking[1m]"),
        ("claude-opus-5", "opus"),
        ("claude-sonnet-5", "sonnet"),
        ("claude-haiku-5-5", "haiku"),
        ("opus", "claude-opus-5"),
        ("claude-opus-5", "opus-5"),
        ("opus-5", "claude-opus-5"),
        ("claude-opus-5", "anthropic/claude-opus-5"),
        ("anthropic/claude-opus-5", "claude-opus-5"),
        ("claude-sonnet-4-5", "claude-sonnet-4.5"),
        ("claude-sonnet-4.5", "claude-sonnet-4-5"),
        ("claude-opus-5-5", "claude-opus-5"),
        ("claude-opus-5", "claude-opus-5-5"),
        ("claude-sonnet-4-6", "claude-sonnet-4-5"),
        ("claude-opus-4-8", "claude-sonnet-4-6"),
    ] {
        assert!(
            !allowed(
                Platform::Claude,
                ModelFilterMode::Allowlist,
                &[listed],
                requested
            ),
            "名单 {listed} 不应放行 {requested}"
        );
        assert!(
            allowed(
                Platform::Claude,
                ModelFilterMode::Denylist,
                &[listed],
                requested
            ),
            "黑名单 {listed} 不应拦下 {requested}"
        );
    }
}

#[test]
fn gemini_lists_match_exactly_after_dropping_the_resource_prefix() {
    assert!(allowed(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &[" models/Foo "],
        "FOO"
    ));
    assert!(allowed(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &["Foo"],
        " models/foo "
    ));
    assert!(!allowed(
        Platform::Gemini,
        ModelFilterMode::Denylist,
        &["models/Foo"],
        "foo"
    ));
    for (listed, requested) in [
        ("gemini-2.5-pro", "gemini-2.0-pro"),
        ("gemini-2.5-pro", "gemini-2.5-pro-thinking"),
        ("gemini-2.5-pro", "gemini-2-5-pro"),
        ("gemini-4-carbon", "gemini-4-carbon-001"),
        ("gemini-4-carbon-001", "gemini-4-carbon"),
        ("claude-sonnet-4-6", "sonnet"),
    ] {
        assert!(!allowed(
            Platform::Gemini,
            ModelFilterMode::Allowlist,
            &[listed],
            requested
        ));
        assert!(allowed(
            Platform::Gemini,
            ModelFilterMode::Denylist,
            &[listed],
            requested
        ));
    }
    // 名单里只有空白项：等于没有可比对的名字，白名单什么都不放行。
    assert!(!allowed(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &[" ", "models/"],
        "foo"
    ));
    assert!(allowed(
        Platform::Gemini,
        ModelFilterMode::Denylist,
        &[" ", "models/"],
        "foo"
    ));
}

/// 账号名单只有 `claude-opus-5-5`：写了 `claude-opus-5 -> claude-opus-5-5` 才能接 opus-5，没写就不接。
#[test]
fn allowlist_is_checked_against_the_name_sent_upstream() {
    let listed = ["claude-opus-5-5"];
    let rules = vec![rule("claude-opus-5", "claude-opus-5-5")];
    for mode in [
        ModelMappingMode::PassthroughMapping,
        ModelMappingMode::DirectMapping,
        ModelMappingMode::ProcessedMapping,
    ] {
        assert!(
            allowed_with(
                ModelFilterMode::Allowlist,
                &listed,
                &["claude-opus-5"],
                mapping(mode, &rules)
            ),
            "{mode:?}: 映射后发的是 opus-5-5"
        );
        assert!(
            allowed_with(
                ModelFilterMode::Allowlist,
                &listed,
                &["claude-opus-5-5"],
                mapping(mode, &rules)
            ),
            "{mode:?}: 直接请求 opus-5-5"
        );
        assert!(
            !allowed_with(
                ModelFilterMode::Allowlist,
                &listed,
                &["claude-opus-5"],
                mapping(mode, &[])
            ),
            "{mode:?}: 没有规则时 opus-5 原样外发，不在名单里"
        );
        assert!(
            !allowed_with(
                ModelFilterMode::Allowlist,
                &listed,
                &["claude-sonnet-5"],
                mapping(mode, &rules)
            ),
            "{mode:?}: 没被映射的其它模型"
        );
    }
    // 规则存在但账号是“直接使用请求模型”：规则不生效。
    assert!(!allowed_with(
        ModelFilterMode::Allowlist,
        &listed,
        &["claude-opus-5"],
        mapping(ModelMappingMode::Passthrough, &rules)
    ));
    // 停用的规则不算。
    let mut disabled = rules.clone();
    disabled[0].enabled = false;
    assert!(!allowed_with(
        ModelFilterMode::Allowlist,
        &listed,
        &["claude-opus-5"],
        mapping(ModelMappingMode::PassthroughMapping, &disabled)
    ));
}

/// 名单写的是映射前的名字、映射目标不在名单里：发给上游的名字不在名单里，接不了。
#[test]
fn allowlist_with_only_the_pre_mapping_name_does_not_accept_the_mapped_request() {
    let rules = vec![rule("claude-opus-5", "provider-opus")];
    assert!(!allowed_with(
        ModelFilterMode::Allowlist,
        &["claude-opus-5"],
        &["claude-opus-5"],
        mapping(ModelMappingMode::PassthroughMapping, &rules)
    ));
    assert!(allowed_with(
        ModelFilterMode::Allowlist,
        &["claude-opus-5", "provider-opus"],
        &["claude-opus-5"],
        mapping(ModelMappingMode::PassthroughMapping, &rules)
    ));
    // 映射目标按大小写不敏感比对。
    let rules = vec![rule("claude-opus-5", " Provider-Opus ")];
    assert!(allowed_with(
        ModelFilterMode::Allowlist,
        &["provider-opus"],
        &["claude-opus-5"],
        mapping(ModelMappingMode::PassthroughMapping, &rules)
    ));
}

/// 全局映射把 opus-5 换成 opus-5-5 之后，各种账号映射模式会发出什么。
#[test]
fn global_mapping_reaches_the_account_according_to_its_mapping_mode() {
    let names = ["claude-opus-5", "claude-opus-5-5"];
    let listed_target = ["claude-opus-5-5"];
    let listed_original = ["claude-opus-5"];
    // 直接使用请求模型 / 请求模型优先映射：不看全局映射，发的还是 opus-5。
    for mode in [
        ModelMappingMode::Passthrough,
        ModelMappingMode::PassthroughMapping,
    ] {
        assert!(!allowed_with(
            ModelFilterMode::Allowlist,
            &listed_target,
            &names,
            mapping(mode, &[])
        ));
        assert!(allowed_with(
            ModelFilterMode::Allowlist,
            &listed_original,
            &names,
            mapping(mode, &[])
        ));
    }
    // 账号规则没命中时用全局映射后的名字。
    for mode in [
        ModelMappingMode::DirectMapping,
        ModelMappingMode::ProcessedMapping,
    ] {
        assert!(allowed_with(
            ModelFilterMode::Allowlist,
            &listed_target,
            &names,
            mapping(mode, &[])
        ));
        assert!(!allowed_with(
            ModelFilterMode::Allowlist,
            &listed_original,
            &names,
            mapping(mode, &[])
        ));
    }
    // direct_mapping 的账号规则按请求原名匹配，processed_mapping 按全局映射后的名字匹配。
    let on_original = vec![rule("claude-opus-5", "upstream-a")];
    let on_processed = vec![rule("claude-opus-5-5", "upstream-b")];
    assert!(allowed_with(
        ModelFilterMode::Allowlist,
        &["upstream-a"],
        &names,
        mapping(ModelMappingMode::DirectMapping, &on_original)
    ));
    assert!(!allowed_with(
        ModelFilterMode::Allowlist,
        &["upstream-b"],
        &names,
        mapping(ModelMappingMode::DirectMapping, &on_processed)
    ));
    assert!(allowed_with(
        ModelFilterMode::Allowlist,
        &["upstream-b"],
        &names,
        mapping(ModelMappingMode::ProcessedMapping, &on_processed)
    ));
    assert!(!allowed_with(
        ModelFilterMode::Allowlist,
        &["upstream-a"],
        &names,
        mapping(ModelMappingMode::ProcessedMapping, &on_original)
    ));
}

#[test]
fn account_that_requires_a_mapping_hit_cannot_take_unmapped_models() {
    let rules = vec![rule("claude-opus-5", "claude-opus-5-5")];
    for mode in [
        ModelMappingMode::PassthroughMapping,
        ModelMappingMode::DirectMapping,
        ModelMappingMode::ProcessedMapping,
    ] {
        let strict = AccountModelMapping {
            mode,
            rules: &rules,
            require_match: true,
        };
        // 名单为空也接不了：发不出去。
        assert!(!allowed_with(
            ModelFilterMode::Allowlist,
            &[],
            &["claude-sonnet-5"],
            strict
        ));
        assert!(!allowed_with(
            ModelFilterMode::Denylist,
            &["something-else"],
            &["claude-sonnet-5"],
            strict
        ));
        assert!(allowed_with(
            ModelFilterMode::Allowlist,
            &[],
            &["claude-opus-5"],
            strict
        ));
        assert!(allowed_with(
            ModelFilterMode::Allowlist,
            &["claude-opus-5-5"],
            &["claude-opus-5"],
            strict
        ));
        let strict_without_rules = AccountModelMapping {
            mode,
            rules: &[],
            require_match: true,
        };
        assert!(!allowed_with(
            ModelFilterMode::Allowlist,
            &[],
            &["claude-opus-5"],
            strict_without_rules
        ));
    }
    // “直接使用请求模型”不走规则，也就没有“必须命中”。
    let passthrough = AccountModelMapping {
        mode: ModelMappingMode::Passthrough,
        rules: &rules,
        require_match: true,
    };
    assert!(allowed_with(
        ModelFilterMode::Allowlist,
        &[],
        &["claude-sonnet-5"],
        passthrough
    ));
}

#[test]
fn denylist_blocks_the_request_name_the_global_target_and_the_outbound_name() {
    let rules = vec![rule("alias", "blocked-upstream")];
    // 发给上游的名字在黑名单里。
    assert!(!allowed_with(
        ModelFilterMode::Denylist,
        &["blocked-upstream"],
        &["alias"],
        mapping(ModelMappingMode::PassthroughMapping, &rules)
    ));
    // 请求原名在黑名单里，即使映射后发的是别的名字。
    assert!(!allowed_with(
        ModelFilterMode::Denylist,
        &["alias"],
        &["alias"],
        mapping(ModelMappingMode::PassthroughMapping, &rules)
    ));
    // 全局映射后的名字在黑名单里，即使账号不看全局映射。
    assert!(!allowed_with(
        ModelFilterMode::Denylist,
        &["global-target"],
        &["alias", "global-target"],
        mapping(ModelMappingMode::Passthrough, &[])
    ));
    assert!(allowed_with(
        ModelFilterMode::Denylist,
        &["unrelated"],
        &["alias", "global-target"],
        mapping(ModelMappingMode::PassthroughMapping, &rules)
    ));
    // 黑名单同样只按精确名字比对。
    assert!(allowed_with(
        ModelFilterMode::Denylist,
        &["blocked-upstream-thinking"],
        &["alias"],
        mapping(ModelMappingMode::PassthroughMapping, &rules)
    ));
}

#[test]
fn gemini_mapping_target_with_resource_prefix_matches_the_list() {
    let rules = vec![rule("alias", "models/Blocked")];
    let names = strings(&["alias"]);
    let check = |mode, listed: &[&str]| {
        account_model_filter_allows_for_platform(
            Platform::Gemini,
            mode,
            &strings(listed),
            Some(&names),
            mapping(ModelMappingMode::PassthroughMapping, &rules),
        )
    };
    assert!(!check(ModelFilterMode::Denylist, &["blocked"]));
    assert!(check(ModelFilterMode::Allowlist, &["blocked"]));
    assert!(!check(ModelFilterMode::Allowlist, &["alias"]));
}

/// 没有可用规则时走的是捷径，结果必须和完整的映射处理一致。
#[test]
fn outbound_model_matches_the_dispatch_mapping_for_every_mode() {
    let original = "claude-opus-5";
    let processed = "claude-opus-5-5";
    let rule_sets: Vec<Vec<ModelMappingRule>> = vec![
        vec![],
        vec![{
            let mut disabled = rule("claude-opus-5", "never");
            disabled.enabled = false;
            disabled
        }],
        vec![rule("claude-opus-5", "Upstream-A")],
        vec![rule("claude-opus-5-5", "upstream-b")],
        vec![rule("something-else", "upstream-c")],
        vec![
            rule("claude-opus-5", " "),
            rule("claude-opus-5", "upstream-d"),
        ],
    ];
    for mode in [
        ModelMappingMode::Passthrough,
        ModelMappingMode::PassthroughMapping,
        ModelMappingMode::DirectMapping,
        ModelMappingMode::ProcessedMapping,
    ] {
        for rules in &rule_sets {
            for require_match in [false, true] {
                let expected = process_model(
                    ModelProcessingInput {
                        original_model: Some(original),
                        processed_model: Some(processed),
                    },
                    ModelProcessingConfig {
                        mode: mode.processing_mode(),
                        rules,
                        require_mapping_match: require_match,
                    },
                )
                .ok()
                .map(|result| result.model.trim().to_ascii_lowercase());
                let actual = account_outbound_model(
                    Platform::Claude,
                    AccountModelMapping {
                        mode,
                        rules,
                        require_match,
                    },
                    original,
                    processed,
                )
                .map(Cow::into_owned);
                assert_eq!(
                    actual, expected,
                    "{mode:?} require_match={require_match} rules={rules:?}"
                );
            }
        }
    }
}

#[test]
fn list_cache_is_keyed_by_platform_and_content() {
    let mut cache = SupportedModelsCache::default();
    let models = strings(&["models/Foo", " ", "Bar"]);
    let gemini = cache.normalized(Platform::Gemini, &models);
    assert_eq!(
        gemini.models,
        ["foo", "bar"].into_iter().map(String::from).collect()
    );
    // 同一份原始列表在 Claude 下比对形式不同，不能复用 Gemini 的结果。
    let claude = cache.normalized(Platform::Claude, &models);
    assert_eq!(
        claude.models,
        ["models/foo", "bar"]
            .into_iter()
            .map(String::from)
            .collect()
    );
    assert!(std::rc::Rc::ptr_eq(
        &gemini,
        &cache.normalized(Platform::Gemini, &models)
    ));
    assert!(std::rc::Rc::ptr_eq(
        &claude,
        &cache.normalized(Platform::Claude, &models)
    ));
    // 列表内容变了就是另一份。
    let changed = strings(&["models/Foo", "Baz"]);
    assert!(
        cache
            .normalized(Platform::Gemini, &changed)
            .models
            .contains("baz")
    );
    assert!(!gemini.models.contains("baz"));
}

#[test]
fn list_cache_is_bounded() {
    let mut cache = SupportedModelsCache::default();
    for index in 0..(SUPPORTED_MODELS_CACHE_MAX_LISTS * 2) {
        cache.normalized(Platform::Claude, &[format!("model-{index}")]);
        assert!(cache.lists.len() <= SUPPORTED_MODELS_CACHE_MAX_LISTS);
    }
}

#[test]
fn route_model_rules_match_exact_names_and_trailing_wildcards_only() {
    let allow = |rules: &[&str]| RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: strings(rules),
    };
    for platform in Platform::ALL {
        let exact = allow(&["Claude-Opus-5"]);
        assert!(route_model_rule_allows_for_platform(
            platform,
            &exact,
            " claude-opus-5 "
        ));
        for other in [
            "claude-opus-5-thinking",
            "claude-opus-5[1m]",
            "claude-opus-5-20260101",
            "claude-opus-5-5",
            "opus",
            "anthropic/claude-opus-5",
        ] {
            assert!(
                !route_model_rule_allows_for_platform(platform, &exact, other),
                "{platform:?}: {other} 不是 claude-opus-5"
            );
        }
        let prefix = allow(&["claude-opus-*"]);
        for matching in [
            "claude-opus-5",
            "CLAUDE-OPUS-5-5",
            "claude-opus-4-6-thinking[1m]",
        ] {
            assert!(route_model_rule_allows_for_platform(
                platform, &prefix, matching
            ));
        }
        for other in [
            "claude-sonnet-5",
            "anthropic/claude-opus-5",
            "my-claude-opus-5",
        ] {
            assert!(!route_model_rule_allows_for_platform(
                platform, &prefix, other
            ));
        }
        assert!(route_model_rule_allows_for_platform(
            platform,
            &allow(&["*"]),
            "arbitrary-model"
        ));
        let deny = RouteRule {
            mode: RouteRuleMode::DenyList,
            rules: strings(&["claude-opus-5", "gemini-4-*"]),
        };
        assert!(!route_model_rule_allows_for_platform(
            platform,
            &deny,
            "CLAUDE-OPUS-5"
        ));
        assert!(!route_model_rule_allows_for_platform(
            platform,
            &deny,
            "gemini-4-carbon"
        ));
        assert!(route_model_rule_allows_for_platform(
            platform,
            &deny,
            "claude-opus-5-thinking"
        ));
        let allow_all = RouteRule {
            mode: RouteRuleMode::AllowAll,
            rules: strings(&["claude-opus-5"]),
        };
        assert!(route_model_rule_allows_for_platform(
            platform, &allow_all, "anything"
        ));
    }
    // `models/` 前缀只有 Gemini 去掉。
    let gemini_rule = allow(&["models/Foo", "models/bar-*"]);
    assert!(route_model_rule_allows_for_platform(
        Platform::Gemini,
        &gemini_rule,
        " foo "
    ));
    assert!(route_model_rule_allows_for_platform(
        Platform::Gemini,
        &gemini_rule,
        "models/BAR-2"
    ));
    assert!(!route_model_rule_allows_for_platform(
        Platform::Gemini,
        &gemini_rule,
        "baz-bar-2"
    ));
    assert!(!route_model_rule_allows_for_platform(
        Platform::Claude,
        &gemini_rule,
        "foo"
    ));
}

#[test]
fn normalizes_supported_models() {
    assert_eq!(
        normalize_supported_models(vec![
            " Claude-Sonnet-4 ".to_string(),
            "".to_string(),
            "claude-sonnet-4".to_string(),
            "claude-haiku-4".to_string(),
        ]),
        vec!["claude-sonnet-4", "claude-haiku-4"]
    );
    assert_eq!(
        normalize_supported_models_for_platform(
            Platform::Gemini,
            strings(&[" models/Foo ", "foo", "", "Bar"])
        ),
        vec!["foo", "bar"]
    );
}
