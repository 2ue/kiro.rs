use crate::config::{ModelMappingConfig, ModelResolutionMode};

pub use crate::common::contracts::models::{ModelResolution, ModelResolutionSource};

pub fn resolve_model_with_catalog(
    requested_model: &str,
    upstream_models: &[String],
) -> ModelResolution {
    resolve_model_with_catalog_and_mode(
        requested_model,
        upstream_models,
        ModelResolutionMode::Compatible,
    )
}

pub fn resolve_model_with_catalog_and_mode(
    requested_model: &str,
    upstream_models: &[String],
    mode: ModelResolutionMode,
) -> ModelResolution {
    resolve_model_with_catalog_mapping_and_mode(
        requested_model,
        upstream_models,
        mode,
        &ModelMappingConfig::default(),
    )
}

pub fn resolve_model_with_catalog_mapping_and_mode(
    requested_model: &str,
    upstream_models: &[String],
    mode: ModelResolutionMode,
    model_mapping: &ModelMappingConfig,
) -> ModelResolution {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .model_rules()
        .resolve(requested_model, upstream_models, mode, model_mapping)
}
