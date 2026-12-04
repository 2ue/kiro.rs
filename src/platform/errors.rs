use std::time::Duration;

use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
};
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::errors::{ErrorClassifierConfig, PublicError, UpstreamFailure};

pub trait UpstreamErrorClassifier: Send + Sync {
    fn success_error_failure(
        &self,
        _status: StatusCode,
        _body: &Bytes,
        _headers: &HeaderMap,
        _config: &ErrorClassifierConfig,
        _retry_after: Option<Duration>,
    ) -> Option<UpstreamFailure> {
        None
    }
    fn is_client_request_error(&self, _failure: &UpstreamFailure) -> bool {
        false
    }
    fn model_precheck_rejects(&self, enabled_accounts: usize, accepts_model: bool) -> bool {
        enabled_accounts > 0 && !accepts_model
    }
    fn model_precheck_uses_public_diagnostics(&self) -> bool {
        false
    }
    fn model_precheck_public_message(&self, requested_model: &str) -> String {
        format!("model: {requested_model}")
    }
    fn retry_status_policy_applies(&self, _failure: &UpstreamFailure) -> bool {
        false
    }
    fn event_may_be_error(&self, event: &[u8]) -> bool;
    fn classify(
        &self,
        status: StatusCode,
        body: Bytes,
        headers: HeaderMap,
        config: &ErrorClassifierConfig,
        retry_after: Option<Duration>,
    ) -> UpstreamFailure;
    fn success_body_is_error(&self, body: &[u8]) -> bool;
    fn stream_payload_is_error(&self, explicit_error_event: bool, value: &Value) -> bool;
    fn model_unavailable(&self, lower_message: &str) -> bool;
    fn invalid_model(&self, lower_message: &str) -> bool;

    fn route_error_type(&self, failure: &UpstreamFailure) -> String;
}

#[derive(Debug, Clone, Copy)]
pub enum ProtocolIdKind {
    Message,
    ToolUse,
    ServerToolUse,
    Request,
}

pub trait DownstreamErrorRenderer: Send + Sync {
    fn public_status(&self, status: StatusCode, _error_type: &str) -> StatusCode {
        status
    }
    fn format_public_message(&self, message: &str, error_id: &str) -> String {
        crate::common::public_error::public_message_with_error_id(message, error_id)
    }
    fn public_error_id<'a>(&self, error_id: &'a str, _request_id: &'a str) -> &'a str {
        error_id
    }
    fn prepare_public_error(
        &self,
        mut error: PublicError,
        error_id: &str,
        request_id: &str,
    ) -> PublicError {
        error.status = self.public_status(error.status, &error.error_type);
        let public_id = self.public_error_id(error_id, request_id);
        error.message = self.format_public_message(&error.message, public_id);
        error
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("x-error-id"));
        error.headers.push(("x-error-id", public_id.to_string()));
        error
    }
    fn stream_public_status(&self) -> StatusCode {
        StatusCode::OK
    }
    fn new_id(&self, kind: ProtocolIdKind) -> String;
    fn status_is_non_retryable_client_error(&self, status: StatusCode) -> bool;
    fn insert_should_retry_header(&self, headers: &mut HeaderMap, status: StatusCode);
    fn sse_builder_with_id(&self, request_id: &str) -> axum::http::response::Builder;
    fn insert_request_id_headers(&self, headers: &mut HeaderMap, request_id: &str);
    fn response_value(&self, error: &PublicError, request_id: &str) -> Value;
    fn stream_error_value(&self, error: &PublicError, request_id: Option<&str>) -> Value;
    fn render(&self, error: &PublicError, request_id: &str) -> Response;
    fn render_stream_event(&self, error: &PublicError, request_id: Option<&str>) -> Bytes;
    fn error_type(&self, failure: &UpstreamFailure) -> &'static str;
}
