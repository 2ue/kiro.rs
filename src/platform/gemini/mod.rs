//! Gemini 下游协议子集；完整适配器由后续阶段注册。

pub(crate) mod errors;
pub(crate) mod ingress;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiIngress;

impl super::ingress::DownstreamProtocol for GeminiIngress {
    fn owns_request(
        &self,
        method: &axum::http::Method,
        uri: &axum::http::Uri,
        headers: &axum::http::HeaderMap,
    ) -> bool {
        ingress::owns_request(method, uri, headers)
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
        Ok(crate::common::contracts::ingress::ProtocolEndpoint {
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
