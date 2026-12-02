use axum::{http::HeaderMap, response::Response};
use bytes::Bytes;

use crate::common::contracts::facts::RequestFacts;

pub(crate) use crate::common::contracts::ingress::{IngressAction, IngressProbe, IngressRoute};

pub(crate) trait RequestIngress: Send + Sync {
    fn ingress_routes(&self) -> &'static [IngressRoute];
    fn extract_downstream_key(&self, headers: &HeaderMap) -> Option<String>;
    fn probe(&self, body: &Bytes, endpoint: &str) -> IngressProbe;
    fn prepare_dispatch(&self, facts: &RequestFacts, body: &Bytes) -> RequestFacts;
    fn hello(&self, request_id: &str) -> Response;
}
