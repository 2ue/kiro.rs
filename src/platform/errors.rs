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

pub trait DownstreamErrorRenderer: Send + Sync {
    fn response_value(&self, error: &PublicError, request_id: &str) -> Value;
    fn stream_error_value(&self, error: &PublicError, request_id: Option<&str>) -> Value;
    fn render(&self, error: &PublicError, request_id: &str) -> Response;
    fn render_stream_event(&self, error: &PublicError, request_id: Option<&str>) -> Bytes;
    fn error_type(&self, failure: &UpstreamFailure) -> &'static str;
}
