pub(crate) mod body;
pub(crate) mod claude;
pub(crate) mod debug;
pub(crate) mod errors;
pub(crate) mod facts;
pub(crate) mod features;
pub(crate) mod gemini;
pub(crate) mod ingress;
pub(crate) mod local;
pub(crate) mod pricing;
pub(crate) mod probe_account;
pub(crate) mod request;
pub(crate) mod request_cache;
pub(crate) mod response;
pub(crate) mod stream;
pub(crate) mod usage;

use std::any::Any;

use bytes::Bytes;

use crate::common::contracts::cache::CacheBlock;
use crate::common::contracts::facts::RequestFacts;
use crate::common::contracts::models::{ModelCapabilityItem, ModelResolution};
#[cfg(test)]
pub use crate::common::contracts::platform::IngressProtocol;
pub use crate::common::contracts::platform::Platform;
use crate::common::contracts::usage::{CacheWriteTtl, RequestCacheTtl, UsageCapabilities};
use crate::config::{
    ModelMappingConfig, ModelResolutionMode, PrefixToolCachePolicy, StableSegmentCachePolicy,
};

pub trait PlatformAdapter: Send + Sync + 'static {
    fn platform(&self) -> Platform;
    fn ingress(&self) -> &'static dyn ingress::RequestIngress;
    fn local_endpoints(&self) -> &'static dyn local::LocalEndpointRenderer;
    fn body_features(&self) -> &'static dyn body::PlatformBodyFeatures;
    fn route_features(&self) -> &'static dyn features::PlatformRouteFeatures;
    fn request_cache(&self) -> &'static dyn request_cache::RequestCacheCodec;
    fn upstream_request(&self) -> &'static dyn request::UpstreamRequestAdapter;
    fn account_probe(&self) -> &'static dyn probe_account::AccountProbe;
    fn model_rules(&self) -> &'static dyn PlatformModelRules;
    fn shaping_inputs(&self) -> &'static dyn ShapingInputs;
    fn usage_capabilities(&self) -> UsageCapabilities;
    fn response_model_rewriter(&self) -> &'static dyn response::ResponseModelRewriter;
    fn early_commit_protocol(&self) -> &'static dyn response::EarlyCommitProtocol;
    fn stream_semantics(&self) -> &'static dyn stream::StreamSemantics;
    fn usage_codec(&self) -> &'static dyn usage::UsageCodec;
    fn debug_summarizer(&self) -> &'static dyn debug::DebugSummarizer;
    fn error_classifier(&self) -> &'static dyn errors::UpstreamErrorClassifier;
    fn error_renderer(&self) -> &'static dyn errors::DownstreamErrorRenderer;
    fn history_sanitizer(
        &self,
        known_tool_names: Vec<String>,
        request_id: Option<String>,
        error_id: Option<String>,
    ) -> Box<dyn stream::StreamTransform>;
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

#[derive(Debug, Clone, Copy)]
pub enum CacheBlockStrategy {
    Full,
    PrefixTool(PrefixToolCachePolicy),
    StableSegment(StableSegmentCachePolicy),
}

pub trait ShapingInputs: Send + Sync {
    fn conversation_id(&self, facts: &RequestFacts, body: &Bytes) -> Option<String>;
    fn conversation_id_from_cache(&self, cache: &(dyn Any + Send + Sync)) -> Option<String>;
    fn input_tokens(&self, facts: &RequestFacts, body: &Bytes) -> i32;
    fn input_tokens_from_cache(&self, cache: &(dyn Any + Send + Sync)) -> i32;
    fn cache_blocks(&self, body: &Bytes, strategy: CacheBlockStrategy) -> Option<Vec<CacheBlock>>;
    fn cache_blocks_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        strategy: CacheBlockStrategy,
    ) -> Option<Vec<CacheBlock>>;
    fn qualifies_for_cache(&self, body: &Bytes, strict: bool, model: &str) -> bool;
    fn qualifies_for_cache_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        strict: bool,
        top_level_marker: bool,
        model: &str,
    ) -> bool;
    fn min_cacheable_tokens(&self, model: &str) -> i32;
    fn request_cache_ttl(&self, body: &Bytes) -> RequestCacheTtl;
    fn request_cache_ttl_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        top_level: Option<CacheWriteTtl>,
    ) -> RequestCacheTtl;
    fn suppress_first_turn_fallback_read_from_cache(&self, cache: &(dyn Any + Send + Sync))
    -> bool;
    fn canonical_ignored_keys(&self) -> &'static [&'static str];
    fn canonicalization_mode(&self) -> crate::common::cache_value::CacheCanonicalizationMode {
        crate::common::cache_value::CacheCanonicalizationMode::LegacyVolatile
    }
    fn implicit_cache_profile(&self) -> bool {
        false
    }
}

mod registry;
pub(crate) use registry::downstream_protocol;
pub use registry::{adapter, registered_adapter, registry};
