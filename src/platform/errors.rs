use std::time::Duration;

use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
};
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::errors::{ErrorClassifierConfig, PublicError, UpstreamFailure};

pub trait UpstreamErrorClassifier: Send + Sync {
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
