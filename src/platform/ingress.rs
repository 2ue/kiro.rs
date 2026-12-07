use axum::{
    http::{HeaderMap, Method, Uri},
    response::Response,
};
use bytes::Bytes;

use crate::common::contracts::facts::RequestFacts;

pub(crate) use crate::common::contracts::ingress::{IngressAction, IngressProbe, IngressRoute};

pub(crate) trait DownstreamProtocol: Send + Sync {
    /// 这个协议是否接手请求：路径形态是本协议独有的，或者是多个协议共用的路径且路由绑定的就是
    /// 本平台。`route_platform` 是请求路径匹配到的路由所绑定的平台；不看请求头。
    fn owns_request(
        &self,
        method: &Method,
        uri: &Uri,
        route_platform: Option<super::Platform>,
    ) -> bool;
    fn resolve_endpoint(
        &self,
        method: &Method,
        uri: &Uri,
    ) -> Result<
        crate::common::contracts::ingress::ProtocolEndpoint,
        crate::common::contracts::ingress::IngressError,
    >;
    fn extract_key(&self, headers: &HeaderMap, uri: &Uri) -> Option<String>;
    fn error_renderer(&self) -> &'static dyn super::errors::DownstreamErrorRenderer;
}

pub(crate) trait RequestIngress: Send + Sync {
    fn ingress_routes(&self) -> &'static [IngressRoute];
    fn extract_downstream_key(&self, headers: &HeaderMap) -> Option<String>;
    fn probe(&self, body: &Bytes, endpoint: &str) -> IngressProbe;
    fn probe_with_context(
        &self,
        body: &Bytes,
        endpoint: &str,
        _context: Option<&(dyn std::any::Any + Send + Sync)>,
    ) -> IngressProbe {
        self.probe(body, endpoint)
    }
    fn prepare_dispatch(&self, facts: &RequestFacts, body: &Bytes) -> RequestFacts;
    fn hello(&self, request_id: &str) -> Response;
}
