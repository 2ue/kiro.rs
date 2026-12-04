use super::*;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn allowed(
    platform: Platform,
    mode: ModelFilterMode,
    listed: &[&str],
    candidates: &[&str],
) -> bool {
    account_model_filter_allows_for_platform(
        platform,
        mode,
        &strings(listed),
        Some(&strings(candidates)),
        ModelMappingMode::Passthrough,
        &[],
    )
}

#[test]
fn gemini_support_normalizes_both_raw_snapshot_lists_and_candidates_without_aliases() {
    assert_eq!(
        normalize_account_support_candidates_for_platform(
            Platform::Gemini,
            [" models/Foo ", "Foo", "foo", " "]
        ),
        strings(&["foo"])
    );
    assert!(allowed(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &[" models/Foo "],
        &["FOO"]
    ));
    assert!(allowed(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &["Foo"],
        &[" models/foo "]
    ));
    for (listed, requested) in [
        ("gemini-2.5-pro", "gemini-2.0-pro"),
        ("gemini-2.5-pro", "gemini-2.5-pro-thinking"),
        ("gemini-2.5-pro", "gemini-2-5-pro"),
        ("claude-sonnet-4-6", "claude-sonnet-4-6-thinking"),
        ("claude-sonnet-4-6", "sonnet"),
    ] {
        assert!(!allowed(
            Platform::Gemini,
            ModelFilterMode::Allowlist,
            &[listed],
            &[requested]
        ));
        assert!(allowed(
            Platform::Gemini,
            ModelFilterMode::Denylist,
            &[listed],
            &[requested]
        ));
    }
}

#[test]
fn gemini_allowlist_and_denylist_preserve_empty_and_missing_candidate_semantics() {
    for mode in [ModelFilterMode::Allowlist, ModelFilterMode::Denylist] {
        assert!(account_model_filter_allows_for_platform(
            Platform::Gemini,
            mode,
            &[],
            None,
            ModelMappingMode::Passthrough,
            &[]
        ));
    }
    assert!(!account_model_filter_allows_for_platform(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &strings(&["foo"]),
        None,
        ModelMappingMode::Passthrough,
        &[]
    ));
    assert!(account_model_filter_allows_for_platform(
        Platform::Gemini,
        ModelFilterMode::Denylist,
        &strings(&["foo"]),
        None,
        ModelMappingMode::Passthrough,
        &[]
    ));
    assert!(!allowed(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &[" ", "models/"],
        &["foo"]
    ));
    assert!(allowed(
        Platform::Gemini,
        ModelFilterMode::Denylist,
        &[" ", "models/"],
        &["foo"]
    ));
    assert!(!allowed(
        Platform::Gemini,
        ModelFilterMode::Denylist,
        &["models/Foo"],
        &["foo"]
    ));
}

#[test]
fn gemini_denylist_checks_the_explicit_mapping_target_without_family_expansion() {
    let mappings = vec![ModelMappingRule {
        enabled: true,
        source: "alias".into(),
        target: "models/Blocked".into(),
        kind: Default::default(),
        note: None,
    }];
    assert!(!account_model_filter_allows_for_platform(
        Platform::Gemini,
        ModelFilterMode::Denylist,
        &strings(&["blocked"]),
        Some(&strings(&["alias"])),
        ModelMappingMode::PassthroughMapping,
        &mappings
    ));
    assert!(!account_model_filter_allows_for_platform(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &strings(&["blocked"]),
        Some(&strings(&["alias"])),
        ModelMappingMode::PassthroughMapping,
        &mappings
    ));
    assert!(account_model_filter_allows_for_platform(
        Platform::Gemini,
        ModelFilterMode::Allowlist,
        &strings(&["alias"]),
        Some(&strings(&["alias"])),
        ModelMappingMode::PassthroughMapping,
        &mappings
    ));
}

#[test]
fn platform_model_rules_keep_exact_models_and_explicit_trailing_wildcards_separate() {
    let exact = crate::config::routes::RouteRule {
        mode: crate::config::RouteRuleMode::AllowList,
        rules: strings(&["models/Foo"]),
    };
    assert!(route_model_rule_allows_for_platform(
        Platform::Gemini,
        &exact,
        " foo "
    ));
    assert!(!route_model_rule_allows_for_platform(
        Platform::Gemini,
        &exact,
        "foo-thinking"
    ));
    let prefix = crate::config::routes::RouteRule {
        mode: crate::config::RouteRuleMode::AllowList,
        rules: strings(&["models/foo-*"]),
    };
    assert!(route_model_rule_allows_for_platform(
        Platform::Gemini,
        &prefix,
        "models/FOO-2"
    ));
    assert!(!route_model_rule_allows_for_platform(
        Platform::Gemini,
        &prefix,
        "bar-foo-2"
    ));
    let deny = crate::config::routes::RouteRule {
        mode: crate::config::RouteRuleMode::DenyList,
        rules: strings(&["models/foo"]),
    };
    assert!(!route_model_rule_allows_for_platform(
        Platform::Gemini,
        &deny,
        "FOO"
    ));
}

#[test]
fn claude_platform_helpers_delegate_to_the_unchanged_existing_algorithms() {
    let models = strings(&["claude-sonnet-4-6"]);
    let candidates = strings(&["claude-sonnet-4-6-thinking"]);
    assert_eq!(
        normalize_account_support_candidates_for_platform(
            Platform::Claude,
            ["claude-sonnet-4-6-thinking"]
        ),
        normalize_account_support_candidates(["claude-sonnet-4-6-thinking"])
    );
    for mode in [ModelFilterMode::Allowlist, ModelFilterMode::Denylist] {
        assert_eq!(
            account_model_filter_allows_for_platform(
                Platform::Claude,
                mode,
                &models,
                Some(&candidates),
                ModelMappingMode::Passthrough,
                &[]
            ),
            account_model_filter_allows(
                mode,
                &models,
                Some(&candidates),
                ModelMappingMode::Passthrough,
                &[]
            )
        );
    }
    let rule = crate::config::routes::RouteRule {
        mode: crate::config::RouteRuleMode::AllowList,
        rules: models,
    };
    assert_eq!(
        route_model_rule_allows_for_platform(Platform::Claude, &rule, "claude-sonnet-4-6-thinking"),
        rule.allows_model("claude-sonnet-4-6-thinking")
    );
}
