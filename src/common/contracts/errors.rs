use std::time::Duration;

use axum::http::StatusCode;

use crate::common::upstream_error::RawUpstreamError;

#[derive(Debug, Clone)]
pub struct UpstreamFailure {
    pub status: Option<StatusCode>,
    pub message: String,
    pub retryable: bool,
    pub auto_disable_reason: Option<String>,
    pub cooldown: Option<(Duration, String)>,
    pub protocol_error: Option<&'static str>,
    pub raw_upstream_error: Option<RawUpstreamError>,
}

impl UpstreamFailure {
    pub fn with_raw_upstream_error(mut self, raw_upstream_error: Option<RawUpstreamError>) -> Self {
        self.raw_upstream_error = raw_upstream_error;
        self
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ErrorClassifierConfig {
    pub rate_limit_cooldown_secs: u64,
    pub server_error_cooldown_secs: u64,
    pub protocol_error_cooldown_secs: u64,
    pub model_unavailable_cooldown_secs: u64,
    pub model_unavailable_cooldown_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct PublicError {
    pub status: StatusCode,
    pub error_type: String,
    pub message: String,
    pub headers: Vec<(&'static str, String)>,
}
