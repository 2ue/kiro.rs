//! Gemini 协议适配器。

pub(crate) mod array_encoder;
pub(crate) mod body_features;
pub(crate) mod debug;
pub(crate) mod early_commit;
pub(crate) mod features;
pub(crate) mod identity_transform;
pub(crate) mod local;
pub(crate) mod models;
pub(crate) mod pricing_source;
pub(crate) mod probe_account;
pub(crate) mod request_cache;
pub(crate) mod response_model;
pub(crate) mod shaping_inputs;
mod sse_encoder;
pub(crate) mod stream;
pub(crate) mod upstream;
pub(crate) mod usage;

pub(crate) mod classifier;
pub(crate) mod errors;
pub(crate) mod ingress;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiIngress;

impl super::ingress::DownstreamProtocol for GeminiIngress {
    fn owns_request(
        &self,
        method: &axum::http::Method,
        uri: &axum::http::Uri,
        route_platform: Option<super::Platform>,
    ) -> bool {
        ingress::owns_request(method, uri, route_platform == Some(super::Platform::Gemini))
    }
    fn resolve_endpoint(
        &self,
        method: &axum::http::Method,
        uri: &axum::http::Uri,
    ) -> Result<
        crate::common::contracts::ingress::ProtocolEndpoint,
        crate::common::contracts::ingress::IngressError,
    > {
        let endpoint = ingress::resolve_endpoint(method, uri)?;
        let context = GeminiRequestContext {
            endpoint: endpoint.clone(),
            query: url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .filter(|(name, _)| name != "key")
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect(),
        };
        Ok(crate::common::contracts::ingress::ProtocolEndpoint {
            platform: super::Platform::Gemini,
            context: std::sync::Arc::new(context),
            action: endpoint.action,
            requested_model: endpoint.requested_model,
            stream: endpoint.stream,
            endpoint_label: endpoint.endpoint_label,
            route_prefix: endpoint.route_prefix,
        })
    }
    fn extract_key(
        &self,
        headers: &axum::http::HeaderMap,
        uri: &axum::http::Uri,
    ) -> Option<String> {
        ingress::extract_downstream_key(headers, uri)
    }
    fn error_renderer(&self) -> &'static dyn super::errors::DownstreamErrorRenderer {
        &errors::GeminiDownstreamErrorRenderer
    }
}

#[cfg(test)]
mod tests;

#[derive(Debug, Clone)]
pub(crate) struct GeminiRequestContext {
    pub(crate) endpoint: ingress::GeminiEndpoint,
    pub(crate) query: Vec<(String, String)>,
}

pub(super) struct GeminiAdapter;

impl super::PlatformAdapter for GeminiAdapter {
    fn platform(&self) -> super::Platform {
        super::Platform::Gemini
    }
    fn non_stream_response_max_bytes(&self) -> Option<usize> {
        Some(stream::MAX_RESPONSE_PAYLOAD_BYTES)
    }
    fn ingress(&self) -> &'static dyn super::ingress::RequestIngress {
        &GeminiIngress
    }
    fn local_endpoints(&self) -> &'static dyn super::local::LocalEndpointRenderer {
        &local::GEMINI_LOCAL_ENDPOINTS
    }
    fn body_features(&self) -> &'static dyn super::body::PlatformBodyFeatures {
        &body_features::GEMINI_BODY_FEATURES
    }
    fn route_features(&self) -> &'static dyn super::features::PlatformRouteFeatures {
        &features::GEMINI_ROUTE_FEATURES
    }
    fn request_cache(&self) -> &'static dyn super::request_cache::RequestCacheCodec {
        &request_cache::GEMINI_REQUEST_CACHE_CODEC
    }
    fn upstream_request(&self) -> &'static dyn super::request::UpstreamRequestAdapter {
        &upstream::GeminiUpstreamRequest
    }
    fn account_probe(&self) -> &'static dyn super::probe_account::AccountProbe {
        &probe_account::GeminiAccountProbe
    }
    fn model_rules(&self) -> &'static dyn super::PlatformModelRules {
        &models::GEMINI_MODEL_RULES
    }
    fn shaping_inputs(&self) -> &'static dyn super::ShapingInputs {
        &shaping_inputs::GEMINI_SHAPING_INPUTS
    }
    fn usage_capabilities(&self) -> crate::common::contracts::usage::UsageCapabilities {
        crate::common::contracts::usage::UsageCapabilities {
            has_cache_creation: false,
            has_cache_write_ttl_split: false,
            requires_explicit_cache_marker: false,
        }
    }
    fn response_model_rewriter(&self) -> &'static dyn super::response::ResponseModelRewriter {
        &response_model::GEMINI_RESPONSE_MODEL_REWRITER
    }
    fn early_commit_protocol(&self) -> &'static dyn super::response::EarlyCommitProtocol {
        &early_commit::GEMINI_EARLY_COMMIT_PROTOCOL
    }
    fn stream_semantics(&self) -> &'static dyn super::stream::StreamSemantics {
        &stream::GEMINI_STREAM_SEMANTICS
    }
    fn usage_codec(&self) -> &'static dyn super::usage::UsageCodec {
        &usage::GEMINI_USAGE_CODEC
    }
    fn debug_summarizer(&self) -> &'static dyn super::debug::DebugSummarizer {
        &debug::GEMINI_DEBUG_SUMMARIZER
    }
    fn error_classifier(&self) -> &'static dyn super::errors::UpstreamErrorClassifier {
        &classifier::GeminiUpstreamErrorClassifier
    }
    fn error_renderer(&self) -> &'static dyn super::errors::DownstreamErrorRenderer {
        &errors::GeminiDownstreamErrorRenderer
    }
    fn history_sanitizer(
        &self,
        _known_tool_names: Vec<String>,
        _request_id: Option<String>,
        _error_id: Option<String>,
    ) -> Box<dyn super::stream::StreamTransform> {
        Box::new(identity_transform::GeminiIdentityTransform)
    }
}

#[cfg(test)]
#[path = "tests/fixtures.rs"]
pub(crate) mod fixtures;
