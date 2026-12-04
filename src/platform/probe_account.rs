use axum::http::{HeaderMap, Method};
use bytes::Bytes;
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::ProtocolAccountView;

pub(crate) trait AccountProbe: Send + Sync {
    fn test_model(
        &self,
        explicit: Option<&str>,
        _supported: &[String],
        _seed_models: &[crate::common::contracts::models::ModelCapabilityItem],
    ) -> Result<Option<String>, &'static str> {
        Ok(explicit
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string))
    }

    fn request_url(&self, base_url: &str, model: Option<&str>) -> Result<Url, url::ParseError>;
    #[expect(
        clippy::result_large_err,
        reason = "Preserve the existing adapter failure value contract"
    )]
    fn request_url_for_account(
        &self,
        account: ProtocolAccountView<'_>,
        model: Option<&str>,
    ) -> Result<Url, UpstreamFailure> {
        self.request_url(account.base_url, model)
            .map_err(|_| UpstreamFailure {
                status: None,
                message: "invalid account endpoint".into(),
                retryable: false,
                auto_disable_reason: None,
                cooldown: None,
                protocol_error: None,
                raw_upstream_error: None,
            })
    }
    fn headers(&self, account: ProtocolAccountView<'_>) -> Result<HeaderMap, UpstreamFailure>;
    fn finish_headers(&self, headers_after_overrides: &mut HeaderMap);
    fn test_body(&self, model: &str, prompt: &str) -> (Method, Bytes);
    fn parse_discovered(&self, response_text: &str) -> Vec<String>;
    fn parse_test_response(&self, response_text: &str) -> Option<String>;
}
