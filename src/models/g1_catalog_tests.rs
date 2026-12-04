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
    assert!(!ModelCapabilitiesCatalog::seed_status_for_platform(Platform::Gemini).available);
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
