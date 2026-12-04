use std::collections::HashSet;

use crate::common::contracts::models::{ModelCapabilityItem, ModelResolution};
use crate::config::{ModelMappingConfig, ModelResolutionMode};
use crate::platform::{PlatformModelRules, pricing::PricingSource};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiModelRules;
pub(crate) static GEMINI_MODEL_RULES: GeminiModelRules = GeminiModelRules;

pub(crate) fn normalize(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    model.strip_prefix("models/").unwrap_or(&model).to_string()
}

impl PlatformModelRules for GeminiModelRules {
    fn seed_source(&self) -> &'static str {
        "gemini-seed"
    }
    fn seed_models(&self) -> Vec<ModelCapabilityItem> {
        // Await a sourced real model catalog; synthetic fixture ids are never production seeds.
        Vec::new()
    }
    fn resolve(
        &self,
        requested: &str,
        available: &[String],
        mode: ModelResolutionMode,
        _mapping: &ModelMappingConfig,
    ) -> ModelResolution {
        let requested = normalize(requested);
        if requested.is_empty() {
            return ModelResolution::unsupported(requested);
        }
        let available: HashSet<_> = available.iter().map(|model| normalize(model)).collect();
        if available.contains(&requested) {
            ModelResolution::exact(requested)
        } else if mode == ModelResolutionMode::ExactOnly {
            ModelResolution::unsupported(requested)
        } else {
            ModelResolution::pass_through(requested)
        }
    }
    fn support_variants(&self, model: &str) -> Vec<String> {
        self.allowlist_variants(model)
    }
    fn allowlist_variants(&self, model: &str) -> Vec<String> {
        self.normalize_routing_model_id(model).into_iter().collect()
    }
    fn support_list_variants(&self, model: &str) -> Vec<String> {
        self.allowlist_variants(model)
    }
    fn normalize_routing_model_id(&self, model: &str) -> Option<String> {
        let value = normalize(model);
        (!value.is_empty()).then_some(value)
    }
    fn base_model(&self, model: &str) -> String {
        normalize(model)
    }
    fn pricing_source(&self) -> &'static dyn PricingSource {
        &super::pricing_source::GEMINI_PRICING_SOURCE
    }
}

#[cfg(test)]
#[path = "tests/models.rs"]
mod tests;
