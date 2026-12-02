use axum::http::{HeaderMap, Method};
use bytes::Bytes;
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::ProtocolAccountView;

pub(crate) trait AccountProbe: Send + Sync {
    fn request_url(&self, base_url: &str, model: Option<&str>) -> Result<Url, url::ParseError>;
    fn headers(&self, account: ProtocolAccountView<'_>) -> Result<HeaderMap, UpstreamFailure>;
    fn finish_headers(&self, headers_after_overrides: &mut HeaderMap);
    fn test_body(&self, model: &str, prompt: &str) -> (Method, Bytes);
    fn parse_discovered(&self, response_text: &str) -> Vec<String>;
    fn parse_test_response(&self, response_text: &str) -> Option<String>;
}
