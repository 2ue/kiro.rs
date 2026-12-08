use super::*;
use crate::common::contracts::models::ModelResolutionOutcome;
use crate::config::ModelMappingRule;
use crate::models::resolution::ModelResolutionSource;

fn item(platform: Platform, model: &str, output: i32) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform,
        model: model.to_string(),
        listed: true,
        display_name: model.to_string(),
        description: None,
        max_input_tokens: None,
        max_output_tokens: Some(output),
        supports_prompt_caching: None,
        supported_input_types: vec!["TEXT".to_string()],
        source: Some(MANUAL_SOURCE.to_string()),
    }
}

fn catalog_with(platform: Platform, models: &[&str]) -> ModelCapabilitiesCatalog {
    let catalog = ModelCapabilitiesCatalog::new();
    catalog.replace_models_for_platform(
        platform,
        models
            .iter()
            .map(|model| item(platform, model, 10))
            .collect(),
    );
    catalog
}

fn mapping(rules: &[(&str, &str)]) -> ModelMappingConfig {
    ModelMappingConfig {
        enabled: true,
        rules: rules
            .iter()
            .map(|(source, target)| ModelMappingRule {
                enabled: true,
                source: (*source).to_string(),
                target: (*target).to_string(),
                kind: Default::default(),
                note: None,
            })
            .collect(),
    }
}

fn no_mapping() -> ModelMappingConfig {
    ModelMappingConfig::default()
}

fn ids(status: &ModelCapabilitiesStatus) -> Vec<&str> {
    status
        .models
        .iter()
        .map(|item| item.model.as_str())
        .collect()
}

#[test]
fn new_catalog_starts_from_the_builtin_table_on_every_platform() {
    let catalog = ModelCapabilitiesCatalog::new();
    for platform in Platform::ALL {
        let seed = ModelCapabilitiesCatalog::seed_status_for_platform(platform);
        assert!(seed.available, "{platform:?} 应有内置模型表");
        assert!(seed.models.iter().all(|item| item.platform == platform));
        assert_eq!(ids(&catalog.status_for_platform(platform)), ids(&seed));
        assert!(!catalog.admits_any_model(platform));
    }
    assert!(
        ids(&catalog.status_for_platform(Platform::Gemini)).contains(&"gemini-4-carbon"),
        "Gemini 内置表"
    );
    assert!(
        ids(&catalog.status_for_platform(Platform::Claude)).contains(&"claude-opus-5-5"),
        "Claude 内置表"
    );
}

#[test]
fn same_model_capabilities_and_delete_are_partitioned_by_platform() {
    let catalog = ModelCapabilitiesCatalog::new();
    catalog.upsert_manual_model(item(Platform::Claude, "same", 10));
    catalog.upsert_manual_model_for_platform(
        Platform::Gemini,
        item(Platform::Gemini, "models/SAME", 20),
    );
    assert_eq!(catalog.max_output_tokens_for("same"), Some(10));
    assert_eq!(
        catalog.max_output_tokens_for_platform(Platform::Gemini, "same"),
        Some(20)
    );
    catalog.delete_manual_model_for_platform(Platform::Gemini, "models/same");
    assert_eq!(
        catalog.max_output_tokens_for_platform(Platform::Gemini, "same"),
        None
    );
    assert_eq!(catalog.max_output_tokens_for("same"), Some(10));
}

#[test]
fn non_empty_list_admits_only_the_exact_names_in_it() {
    let catalog = catalog_with(
        Platform::Claude,
        &["claude-opus-5-5", "claude-haiku-4-5-20251001"],
    );
    for requested in [
        "claude-opus-5-5",
        " Claude-Opus-5-5 ",
        "CLAUDE-HAIKU-4-5-20251001",
    ] {
        let resolution =
            catalog.resolve_model_for_platform(Platform::Claude, requested, &no_mapping());
        assert_eq!(
            resolution.source,
            ModelResolutionSource::Listed,
            "{requested}"
        );
        assert_eq!(
            resolution.upstream_model.as_deref(),
            Some(requested.trim().to_ascii_lowercase().as_str())
        );
        assert_eq!(resolution.note, None);
    }
    // 旧版会自动换成清单里模型的写法，现在都是清单外的名字。
    for requested in [
        "claude-opus-5-5-thinking",
        "claude-opus-5-5[1m]",
        "claude-opus-5-5[1m]-thinking",
        "claude-opus-5-5-20260601",
        "claude-haiku-4-5",
        "claude-haiku-4-5-thinking",
        "opus",
        "haiku",
        "sonnet",
        "default",
        "best",
        "opus-5-5",
        "anthropic/claude-opus-5-5",
        "claude-opus-5.5",
        "claude-opus-5",
        "claude-opus-4-8",
        "claude-sonnet-5",
        "claude-opus-9",
        "gpt-5",
    ] {
        let resolution =
            catalog.resolve_model_for_platform(Platform::Claude, requested, &no_mapping());
        assert_eq!(
            resolution.source,
            ModelResolutionSource::Unsupported,
            "{requested}"
        );
        assert_eq!(resolution.upstream_model, None, "{requested}");
        assert_eq!(resolution.requested_model, requested);
    }
}

#[test]
fn hidden_entries_are_still_admitted() {
    let catalog = ModelCapabilitiesCatalog::new();
    let mut hidden = item(Platform::Claude, "internal-only", 10);
    hidden.listed = false;
    catalog.replace_models_for_platform(Platform::Claude, vec![hidden]);
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "internal-only", &no_mapping())
            .source,
        ModelResolutionSource::Listed
    );
}

#[test]
fn empty_list_admits_every_model() {
    let catalog = catalog_with(Platform::Claude, &[]);
    assert!(catalog.admits_any_model(Platform::Claude));
    // 另一个平台不受影响。
    assert!(!catalog.admits_any_model(Platform::Gemini));
    for requested in [
        "claude-opus-5-5",
        "claude-opus-5-5-thinking",
        "opus",
        "Provider/Custom-Model@2026",
    ] {
        let resolution =
            catalog.resolve_model_for_platform(Platform::Claude, requested, &no_mapping());
        assert_eq!(
            resolution.source,
            ModelResolutionSource::PassThrough,
            "{requested}"
        );
        assert_eq!(
            resolution.upstream_model.as_deref(),
            Some(requested.to_ascii_lowercase().as_str())
        );
    }
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "  ", &no_mapping())
            .source,
        ModelResolutionSource::Unsupported,
        "空模型名不算一个模型"
    );
}

#[test]
fn explicit_global_mapping_applies_only_to_admitted_names() {
    let catalog = catalog_with(Platform::Claude, &["claude-opus-5", "claude-sonnet-5"]);
    let rules = mapping(&[
        ("Claude-Opus-5", "Claude-Opus-5-5"),
        ("claude-opus-5", "second-rule-never-wins"),
        ("claude-opus-4-8", "claude-opus-5-5"),
    ]);
    // 映射目标不需要在清单里；目标按规则里写的原样往下传。
    let mapped = catalog.resolve_model_for_platform(Platform::Claude, " CLAUDE-OPUS-5 ", &rules);
    assert_eq!(mapped.source, ModelResolutionSource::Mapping);
    assert_eq!(mapped.requested_model, "claude-opus-5");
    assert_eq!(mapped.upstream_model.as_deref(), Some("Claude-Opus-5-5"));
    assert_eq!(
        mapped.note.as_deref(),
        Some("claude-opus-5 -> Claude-Opus-5-5")
    );
    // 没有规则的清单内模型按原名继续。
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "claude-sonnet-5", &rules)
            .source,
        ModelResolutionSource::Listed
    );
    // 规则的来源名不在清单里：先被清单拒绝，规则用不上。
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "claude-opus-4-8", &rules)
            .source,
        ModelResolutionSource::Unsupported
    );
    // 映射目标本身被直接请求时，同样要先在清单里。
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "claude-opus-5-5", &rules)
            .source,
        ModelResolutionSource::Unsupported
    );
}

#[test]
fn mapping_rules_match_the_exact_source_name_only() {
    let catalog = catalog_with(
        Platform::Claude,
        &[
            "claude-opus-5",
            "claude-opus-5-thinking",
            "claude-opus-5[1m]",
            "claude-opus-5-20260101",
            "opus",
        ],
    );
    let rules = mapping(&[("claude-opus-5", "claude-opus-5-5")]);
    for requested in [
        "claude-opus-5-thinking",
        "claude-opus-5[1m]",
        "claude-opus-5-20260101",
        "opus",
    ] {
        let resolution = catalog.resolve_model_for_platform(Platform::Claude, requested, &rules);
        assert_eq!(
            resolution.source,
            ModelResolutionSource::Listed,
            "{requested} 不是规则的来源名，不能被映射"
        );
        assert_eq!(resolution.upstream_model.as_deref(), Some(requested));
    }
}

#[test]
fn disabled_rules_and_disabled_mapping_do_nothing() {
    let catalog = catalog_with(Platform::Claude, &["claude-opus-5"]);
    let mut one_disabled = mapping(&[
        ("claude-opus-5", "disabled-target"),
        ("claude-opus-5", "enabled-target"),
    ]);
    one_disabled.rules[0].enabled = false;
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "claude-opus-5", &one_disabled)
            .upstream_model
            .as_deref(),
        Some("enabled-target")
    );
    let mut switched_off = mapping(&[("claude-opus-5", "claude-opus-5-5")]);
    switched_off.enabled = false;
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "claude-opus-5", &switched_off)
            .source,
        ModelResolutionSource::Listed
    );
    // 目标为空的规则不算规则。
    let blank_target = mapping(&[("claude-opus-5", "  ")]);
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "claude-opus-5", &blank_target)
            .source,
        ModelResolutionSource::Listed
    );
}

#[test]
fn mapping_applies_with_an_empty_list_too() {
    let catalog = catalog_with(Platform::Claude, &[]);
    let rules = mapping(&[("opus", "claude-opus-5-5")]);
    let mapped = catalog.resolve_model_for_platform(Platform::Claude, "opus", &rules);
    assert_eq!(mapped.source, ModelResolutionSource::Mapping);
    assert_eq!(mapped.upstream_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "sonnet", &rules)
            .source,
        ModelResolutionSource::PassThrough
    );
}

#[test]
fn gemini_names_drop_the_resource_prefix_and_nothing_else() {
    let catalog = catalog_with(Platform::Gemini, &["models/Gemini-4-Carbon"]);
    assert_eq!(
        ids(&catalog.status_for_platform(Platform::Gemini)),
        vec!["gemini-4-carbon"]
    );
    let exact = catalog.resolve_model_for_platform(
        Platform::Gemini,
        " models/GEMINI-4-CARBON ",
        &no_mapping(),
    );
    assert_eq!(exact.source, ModelResolutionSource::Listed);
    assert_eq!(exact.upstream_model.as_deref(), Some("gemini-4-carbon"));
    for requested in [
        "gemini-4",
        "gemini-4-carbon-001",
        "gemini-4-carbon-thinking",
        "gemini-4-hydrogen",
        "claude-opus-5",
    ] {
        assert_eq!(
            catalog
                .resolve_model_for_platform(Platform::Gemini, requested, &no_mapping())
                .source,
            ModelResolutionSource::Unsupported,
            "{requested}"
        );
    }
    let rules = mapping(&[("gemini-4-carbon", "models/gemini-4-neon")]);
    let mapped =
        catalog.resolve_model_for_platform(Platform::Gemini, "models/gemini-4-carbon", &rules);
    assert_eq!(mapped.source, ModelResolutionSource::Mapping);
    assert_eq!(
        mapped.upstream_model.as_deref(),
        Some("models/gemini-4-neon")
    );
    // Claude 的清单是另一份。
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "gemini-4-carbon", &no_mapping())
            .source,
        ModelResolutionSource::Unsupported
    );
}

#[test]
fn only_mapping_and_rejection_travel_with_the_request() {
    let catalog = catalog_with(Platform::Claude, &["claude-opus-5", "claude-sonnet-5"]);
    let rules = mapping(&[("claude-opus-5", "Claude-Opus-5-5")]);
    let outcome = |requested: &str| {
        ModelResolutionOutcome::from(&catalog.resolve_model_for_platform(
            Platform::Claude,
            requested,
            &rules,
        ))
    };
    // 按原名继续的请求不带任何解析结论，外发时用请求里的原始写法。
    assert_eq!(
        outcome("Claude-Sonnet-5"),
        ModelResolutionOutcome::default()
    );
    assert!(!outcome("claude-sonnet-5").is_unsupported());

    let mapped = outcome("claude-opus-5");
    assert_eq!(mapped.upstream_model.as_deref(), Some("Claude-Opus-5-5"));
    assert_eq!(mapped.source.as_deref(), Some("mapping"));
    assert!(!mapped.is_unsupported());

    let rejected = outcome("claude-opus-5-thinking");
    assert!(rejected.is_unsupported());
    assert_eq!(rejected.upstream_model, None);
    assert_eq!(rejected.source.as_deref(), Some("unsupported"));

    let unrestricted = catalog_with(Platform::Claude, &[]);
    assert_eq!(
        ModelResolutionOutcome::from(&unrestricted.resolve_model_for_platform(
            Platform::Claude,
            "anything",
            &no_mapping()
        )),
        ModelResolutionOutcome::default()
    );
}

#[test]
fn empty_explicit_reload_clears_only_target_platform() {
    let catalog = ModelCapabilitiesCatalog::new();
    catalog.upsert_manual_model_for_platform(Platform::Gemini, item(Platform::Gemini, "x", 10));
    let mut status = catalog.status_for_platform(Platform::Gemini);
    status.models.clear();
    catalog.load_persisted_status_for_platform(Platform::Gemini, status);
    assert!(!catalog.status_for_platform(Platform::Gemini).available);
    assert!(catalog.admits_any_model(Platform::Gemini));
    assert!(catalog.status().available);
    assert!(!catalog.admits_any_model(Platform::Claude));

    // Claude 的空清单同样照常生效，不会回到内置模型表。
    let mut claude = catalog.status();
    claude.models.clear();
    catalog.load_persisted_status(claude);
    assert!(catalog.status().models.is_empty());
    assert!(catalog.admits_any_model(Platform::Claude));
}

#[test]
fn remove_models_deletes_any_source_and_reports_what_was_removed() {
    let catalog = ModelCapabilitiesCatalog::new();
    catalog.upsert_manual_model(item(Platform::Claude, "provider-custom", 10));
    let before = catalog.status().models.len();
    let removed = catalog.remove_models_for_platform(
        Platform::Claude,
        &[
            " Claude-Opus-5-5 ".to_string(),
            "provider-custom".to_string(),
            "not-in-the-list".to_string(),
        ],
    );
    assert_eq!(removed, vec!["claude-opus-5-5", "provider-custom"]);
    let after = catalog.status();
    assert_eq!(after.models.len(), before - 2);
    assert!(!ids(&after).contains(&"claude-opus-5-5"));
    assert_eq!(
        catalog
            .resolve_model_for_platform(Platform::Claude, "claude-opus-5-5", &no_mapping())
            .source,
        ModelResolutionSource::Unsupported
    );
    // Gemini 那边同名也不受影响。
    assert!(
        !catalog
            .status_for_platform(Platform::Gemini)
            .models
            .is_empty()
    );

    // 一个个删到空：平台不再限制模型。
    let rest = ids(&catalog.status())
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        catalog.remove_models_for_platform(Platform::Claude, &rest),
        rest
    );
    assert!(catalog.admits_any_model(Platform::Claude));
}

#[test]
fn replace_models_swaps_the_whole_list() {
    let catalog = ModelCapabilitiesCatalog::new();
    let status = catalog.replace_models_for_platform(
        Platform::Claude,
        vec![
            item(Platform::Claude, " Only-One ", 10),
            // 别的平台的条目不会混进来。
            item(Platform::Gemini, "gemini-4-carbon", 10),
            item(Platform::Claude, " ", 10),
        ],
    );
    assert_eq!(ids(&status), vec!["only-one"]);
    assert_eq!(status.model_count, 1);
    assert!(status.available);
    assert_eq!(ids(&catalog.status()), vec!["only-one"]);

    let cleared = catalog.replace_models_for_platform(Platform::Claude, Vec::new());
    assert!(cleared.models.is_empty());
    assert!(!cleared.available);
}

#[test]
fn builtin_lookup_is_exact_and_platform_scoped() {
    let opus = builtin_model_for_platform(Platform::Claude, " Claude-Opus-5-5 ").unwrap();
    assert_eq!(opus.model, "claude-opus-5-5");
    assert_eq!(opus.platform, Platform::Claude);
    assert!(builtin_model_for_platform(Platform::Claude, "claude-opus-5-5-thinking").is_none());
    assert!(builtin_model_for_platform(Platform::Claude, "opus").is_none());
    assert!(builtin_model_for_platform(Platform::Claude, "gemini-4-carbon").is_none());
    assert!(builtin_model_for_platform(Platform::Gemini, "models/gemini-4-carbon").is_some());
    assert!(builtin_model_for_platform(Platform::Gemini, "claude-opus-5-5").is_none());
}

#[test]
fn capability_lookups_use_the_exact_name() {
    let catalog = ModelCapabilitiesCatalog::new();
    assert_eq!(
        catalog.max_output_tokens_for("claude-opus-4-8"),
        Some(128_000)
    );
    for other in [
        "claude-opus-4-8-thinking",
        "claude-opus-4-8[1m]",
        "opus",
        "claude-opus-4.8",
    ] {
        assert_eq!(catalog.max_output_tokens_for(other), None, "{other}");
    }
}
