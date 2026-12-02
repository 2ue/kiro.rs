pub(crate) mod body;
pub(crate) mod body_features;
pub(crate) mod conversation_id;
pub(crate) mod debug;
pub(crate) mod early_commit;
pub(crate) mod errors;
pub(crate) mod features;
pub(crate) mod ingress;
pub(crate) mod local;
pub(crate) mod model_support;
pub(crate) mod models;
pub(crate) mod pricing_source;
pub(crate) mod probe;
pub(crate) mod probe_account;
pub(crate) mod request_cache;
pub(crate) mod response_model;
pub(crate) mod shaping_inputs;
pub(crate) mod stream;
pub(crate) mod tokens;
pub mod types;
pub(crate) mod upstream;
pub(crate) mod usage;

pub(super) struct ClaudeAdapter;

impl super::PlatformAdapter for ClaudeAdapter {
    fn ingress(&self) -> &'static dyn super::ingress::RequestIngress {
        &ClaudeAdapter
    }
    fn local_endpoints(&self) -> &'static dyn super::local::LocalEndpointRenderer {
        &ClaudeAdapter
    }
    fn request_cache(&self) -> &'static dyn super::request_cache::RequestCacheCodec {
        &ClaudeAdapter
    }
    fn body_features(&self) -> &'static dyn super::body::PlatformBodyFeatures {
        &ClaudeAdapter
    }
    fn route_features(&self) -> &'static dyn super::features::PlatformRouteFeatures {
        &ClaudeAdapter
    }
    fn account_probe(&self) -> &'static dyn super::probe_account::AccountProbe {
        &ClaudeAdapter
    }
    fn upstream_request(&self) -> &'static dyn super::request::UpstreamRequestAdapter {
        &ClaudeAdapter
    }
    fn debug_summarizer(&self) -> &'static dyn super::debug::DebugSummarizer {
        &debug::CLAUDE_DEBUG_SUMMARIZER
    }
    fn history_sanitizer(
        &self,
        known_tool_names: Vec<String>,
        request_id: Option<String>,
        error_id: Option<String>,
    ) -> Box<dyn super::stream::StreamTransform> {
        Box::new(features::history_sanitize_stream::ExternalAnthropicTranscriptState::new_with_error_context(known_tool_names, request_id, error_id))
    }
    fn stream_semantics(&self) -> &'static dyn super::stream::StreamSemantics {
        &ClaudeAdapter
    }
    fn usage_codec(&self) -> &'static dyn super::usage::UsageCodec {
        &usage::CLAUDE_USAGE_CODEC
    }
    fn error_classifier(&self) -> &'static dyn super::errors::UpstreamErrorClassifier {
        &ClaudeAdapter
    }
    fn error_renderer(&self) -> &'static dyn super::errors::DownstreamErrorRenderer {
        &ClaudeAdapter
    }
    fn response_model_rewriter(&self) -> &'static dyn super::response::ResponseModelRewriter {
        &ClaudeAdapter
    }
    fn early_commit_protocol(&self) -> &'static dyn super::response::EarlyCommitProtocol {
        &ClaudeAdapter
    }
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
