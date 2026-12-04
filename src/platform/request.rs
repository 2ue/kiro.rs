use axum::http::HeaderMap;
use bytes::Bytes;
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::{ProtocolAccountView, ProtocolPreparePolicy};

pub(crate) trait UpstreamRequestAdapter: Send + Sync {
    fn non_stream_success_is_valid(&self, _headers: &HeaderMap, _body: &[u8]) -> bool {
        true
    }
    fn prepare_body(
        &self,
        body: &Bytes,
        requested_model: Option<&str>,
        outbound_model: Option<&str>,
    ) -> Result<Bytes, UpstreamFailure>;
    fn url(
        &self,
        account: ProtocolAccountView<'_>,
        policy: ProtocolPreparePolicy,
    ) -> Result<Url, UpstreamFailure>;
    #[expect(
        clippy::result_large_err,
        reason = "Preserve the existing adapter failure value contract"
    )]
    fn url_for_request(
        &self,
        account: ProtocolAccountView<'_>,
        policy: ProtocolPreparePolicy,
        _facts: &crate::common::contracts::facts::RequestFacts,
        _outbound_model: Option<&str>,
    ) -> Result<Url, UpstreamFailure> {
        self.url(account, policy)
    }
    fn headers(
        &self,
        account: ProtocolAccountView<'_>,
        downstream: &HeaderMap,
        generic_filtered: HeaderMap,
        request_is_stream: bool,
    ) -> Result<HeaderMap, UpstreamFailure>;
    fn finalize(
        &self,
        account: ProtocolAccountView<'_>,
        headers_after_overrides: &mut HeaderMap,
        body: Bytes,
    ) -> Bytes;
}
