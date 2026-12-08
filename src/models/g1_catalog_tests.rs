use super::*;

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
fn gemini_has_no_claude_seed_or_family_resolution() {
    let catalog = ModelCapabilitiesCatalog::new();
    // W2：Gemini 现在内置官方文本模型种子，但种子只是目录/展示知识——不展开 Claude 家族，
    // 也不会成为调度解析目标。
    let seed = ModelCapabilitiesCatalog::seed_status_for_platform(Platform::Gemini);
    assert!(seed.available);
    assert!(
        seed.models
            .iter()
            .all(|item| item.platform == Platform::Gemini)
    );
    assert!(
        seed.models
            .iter()
            .any(|item| item.model == "gemini-4-carbon")
    );
    // 只存在于种子、没有任何账号/手工目录登记的模型，ExactOnly 下必须判不支持（种子非调度目标）。
    assert_eq!(
        ModelCapabilitiesCatalog::new()
            .resolve_model_with_mapping_for_platform(
                Platform::Gemini,
                "gemini-4-carbon",
                ModelResolutionMode::ExactOnly,
                &ModelMappingConfig::default(),
            )
            .source,
        ModelResolutionSource::Unsupported
    );
    catalog.upsert_manual_model_for_platform(
        Platform::Gemini,
        item(Platform::Gemini, "gemini-2.5-flash", 10),
    );
    let mapping = ModelMappingConfig::default();
    let exact = catalog.resolve_model_with_mapping_for_platform(
        Platform::Gemini,
        " models/GEMINI-2.5-FLASH ",
        ModelResolutionMode::ExactOnly,
        &mapping,
    );
    assert_eq!(exact.upstream_model.as_deref(), Some("gemini-2.5-flash"));
    let unknown = catalog.resolve_model_with_mapping_for_platform(
        Platform::Gemini,
        "gemini-2.5",
        ModelResolutionMode::ExactOnly,
        &mapping,
    );
    assert_eq!(unknown.source, ModelResolutionSource::Unsupported);
    let passthrough = catalog.resolve_model_with_mapping_for_platform(
        Platform::Gemini,
        "gemini-2.5",
        ModelResolutionMode::Compatible,
        &mapping,
    );
    assert_eq!(passthrough.source, ModelResolutionSource::PassThrough);
}

#[test]
fn empty_explicit_reload_clears_only_target_platform() {
    let catalog = ModelCapabilitiesCatalog::new();
    catalog.upsert_manual_model_for_platform(Platform::Gemini, item(Platform::Gemini, "x", 10));
    let mut status = catalog.status_for_platform(Platform::Gemini);
    status.models.clear();
    catalog.load_persisted_status_for_platform(Platform::Gemini, status);
    assert!(!catalog.status_for_platform(Platform::Gemini).available);
    assert!(catalog.status().available);
}

#[test]
fn missing_seed_models_are_added_to_a_persisted_gemini_catalog_without_touching_existing_rows() {
    let mut hidden = item(Platform::Gemini, "gemini-4-carbon", 10);
    hidden.listed = false;
    hidden.source = Some("gemini-seed".to_string());
    let mut status = ModelCapabilitiesStatus {
        available: true,
        source: "gemini-seed".to_string(),
        model_count: 3,
        last_synced_at: None,
        last_error: None,
        models: vec![
            hidden,
            item(Platform::Gemini, "relay-only-model", 10),
            // 旧种子里有、新种子已去掉的条目：保留，由管理员自己决定删不删。
            item(Platform::Gemini, "gemini-2.0-flash", 10),
        ],
    };
    let added = ModelCapabilitiesCatalog::merge_missing_seed_models_for_platform(
        Platform::Gemini,
        &mut status,
    );
    assert!(added.contains(&"gemini-4-hydrogen".to_string()));
    assert!(added.contains(&"gemini-3.8-flash".to_string()));
    assert!(!added.contains(&"gemini-4-carbon".to_string()));
    let carbon = status
        .models
        .iter()
        .find(|model| model.model == "gemini-4-carbon")
        .unwrap();
    assert!(!carbon.listed, "用户关掉的 listed 不能被种子覆盖");
    assert_eq!(carbon.max_output_tokens, Some(10));
    for kept in ["relay-only-model", "gemini-2.0-flash"] {
        assert!(status.models.iter().any(|model| model.model == kept));
    }
    assert_eq!(status.model_count, status.models.len());
    assert!(
        status
            .models
            .iter()
            .all(|model| model.platform == Platform::Gemini)
    );
    // 幂等
    assert!(
        ModelCapabilitiesCatalog::merge_missing_seed_models_for_platform(
            Platform::Gemini,
            &mut status
        )
        .is_empty()
    );

    // 明确清空的目录不会被种子重新填满。
    let mut empty = ModelCapabilitiesStatus {
        available: false,
        source: "gemini-seed".to_string(),
        model_count: 0,
        last_synced_at: None,
        last_error: None,
        models: Vec::new(),
    };
    assert!(
        ModelCapabilitiesCatalog::merge_missing_seed_models_for_platform(
            Platform::Gemini,
            &mut empty
        )
        .is_empty()
    );
    assert!(empty.models.is_empty());
}
