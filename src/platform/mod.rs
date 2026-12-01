pub(crate) mod claude;
pub(crate) mod facts;
pub(crate) mod pricing;

use crate::common::contracts::models::{ModelCapabilityItem, ModelResolution};
pub use crate::common::contracts::platform::{IngressProtocol, Platform};
use crate::config::{ModelMappingConfig, ModelResolutionMode};

pub trait PlatformAdapter: Send + Sync + 'static {
    fn platform(&self) -> Platform;
    fn model_rules(&self) -> &'static dyn PlatformModelRules;
}

pub trait PlatformModelRules: Send + Sync {
    fn seed_source(&self) -> &'static str;
    fn seed_models(&self) -> Vec<ModelCapabilityItem>;
    fn resolve(
        &self,
        requested: &str,
        available: &[String],
        mode: ModelResolutionMode,
        mapping: &ModelMappingConfig,
    ) -> ModelResolution;
    fn support_variants(&self, model: &str) -> Vec<String>;
    fn allowlist_variants(&self, model: &str) -> Vec<String>;
    fn support_list_variants(&self, model: &str) -> Vec<String>;
    fn normalize_routing_model_id(&self, model: &str) -> Option<String>;
    fn base_model(&self, model: &str) -> String;
    fn pricing_source(&self) -> &'static dyn pricing::PricingSource;
}

mod registry;
pub use registry::{adapter, registry};
