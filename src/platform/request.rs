use axum::http::HeaderMap;
use bytes::Bytes;
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::{ProtocolAccountView, ProtocolPreparePolicy};

pub(crate) trait UpstreamRequestAdapter: Send + Sync {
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
