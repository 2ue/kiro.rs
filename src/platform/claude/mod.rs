pub(crate) mod conversation_id;
pub(crate) mod model_support;
pub(crate) mod models;
pub(crate) mod pricing_source;
pub(crate) mod shaping_inputs;
pub(crate) mod tokens;
pub(crate) mod usage;

pub(super) struct ClaudeAdapter;

impl super::PlatformAdapter for ClaudeAdapter {
    fn platform(&self) -> super::Platform {
        super::Platform::Claude
    }
    fn model_rules(&self) -> &'static dyn super::PlatformModelRules {
        &ClaudeAdapter
    }
    fn shaping_inputs(&self) -> &'static dyn super::ShapingInputs {
        &ClaudeAdapter
    }
    fn usage_capabilities(&self) -> crate::common::contracts::usage::UsageCapabilities {
        crate::common::contracts::usage::UsageCapabilities {
            has_cache_creation: true,
            has_cache_write_ttl_split: true,
            requires_explicit_cache_marker: true,
        }
    }
}

impl super::PlatformModelRules for ClaudeAdapter {
    fn seed_source(&self) -> &'static str {
        models::SEED_SOURCE
    }
    fn seed_models(&self) -> Vec<crate::common::contracts::models::ModelCapabilityItem> {
        models::seed_model_capabilities()
    }
    fn resolve(
        &self,
        requested: &str,
        available: &[String],
        mode: crate::config::ModelResolutionMode,
        mapping: &crate::config::ModelMappingConfig,
    ) -> crate::common::contracts::models::ModelResolution {
        models::resolve_model_with_catalog_mapping_and_mode(requested, available, mode, mapping)
    }
    fn support_variants(&self, model: &str) -> Vec<String> {
        model_support::account_model_request_variants(model)
    }
    fn allowlist_variants(&self, model: &str) -> Vec<String> {
        model_support::account_model_allowlist_variants(model)
    }
    fn support_list_variants(&self, model: &str) -> Vec<String> {
        model_support::support_match_variants(model.to_string())
    }
    fn normalize_routing_model_id(&self, model: &str) -> Option<String> {
        model_support::normalize_routing_model_id(model)
    }
    fn base_model(&self, model: &str) -> String {
        model_support::split_account_model_suffix(model).0
    }
    fn pricing_source(&self) -> &'static dyn super::pricing::PricingSource {
        &pricing_source::CLAUDE_PRICING_SOURCE
    }
}
