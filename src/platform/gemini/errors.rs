use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use serde_json::{Value, json};

use crate::common::contracts::errors::{PublicError, UpstreamFailure};
use crate::platform::errors::{DownstreamErrorRenderer, ProtocolIdKind};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiDownstreamErrorRenderer;

pub(crate) fn downstream_status(status: StatusCode) -> (StatusCode, &'static str) {
    match status.as_u16() {
        400 => (StatusCode::BAD_REQUEST, "INVALID_ARGUMENT"),
        401 => (StatusCode::UNAUTHORIZED, "UNAUTHENTICATED"),
        403 => (StatusCode::FORBIDDEN, "PERMISSION_DENIED"),
        404 => (StatusCode::NOT_FOUND, "NOT_FOUND"),
        429 => (StatusCode::TOO_MANY_REQUESTS, "RESOURCE_EXHAUSTED"),
        413 => (StatusCode::PAYLOAD_TOO_LARGE, "RESOURCE_EXHAUSTED"),
        415 => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "INVALID_ARGUMENT"),
        503 => (StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
    }
}

pub(crate) fn render_error_value(
    status: StatusCode,
    public_message: &str,
    request_id: &str,
) -> Value {
    let (status, google_status) = downstream_status(status);
    json!({
        "error": {
            "code": status.as_u16(),
            "message": format!("{public_message} (error id: {request_id})"),
            "status": google_status,
        }
    })
}

pub(crate) fn render_error(error: &PublicError, request_id: &str) -> Response {
    let renderer = GeminiDownstreamErrorRenderer;
    let error = renderer.prepare_public_error(error.clone(), request_id, request_id);
    renderer.render(&error, request_id)
}

pub(crate) fn render_stream_array_tail(
    error: &PublicError,
    request_id: Option<&str>,
    wrote_any: bool,
) -> Bytes {
    let value = GeminiDownstreamErrorRenderer.stream_error_value(error, request_id);
    let separator = if wrote_any { "," } else { "" };
    Bytes::from(format!("{separator}{value}]"))
}

impl DownstreamErrorRenderer for GeminiDownstreamErrorRenderer {
    fn public_status(&self, status: StatusCode, error_type: &str) -> StatusCode {
        if status.as_u16() == 529 || error_type == "overloaded_error" {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            downstream_status(status).0
        }
    }
    fn format_public_message(&self, message: &str, error_id: &str) -> String {
        format!("{message} (error id: {error_id})")
    }
    fn public_error_id<'a>(&self, _error_id: &'a str, request_id: &'a str) -> &'a str {
        request_id
    }
    fn stream_public_status(&self) -> StatusCode {
        StatusCode::SERVICE_UNAVAILABLE
    }
    fn new_id(&self, kind: ProtocolIdKind) -> String {
        let prefix = match kind {
            ProtocolIdKind::Request => "req",
            ProtocolIdKind::Message => "msg",
            ProtocolIdKind::ToolUse => "tool",
            ProtocolIdKind::ServerToolUse => "server_tool",
        };
        format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
    }

    fn status_is_non_retryable_client_error(&self, status: StatusCode) -> bool {
        status.is_client_error()
    }

    fn insert_should_retry_header(&self, headers: &mut HeaderMap, status: StatusCode) {
        if self.status_is_non_retryable_client_error(status) {
            headers.insert("x-should-retry", HeaderValue::from_static("false"));
        }
    }

    fn sse_builder_with_id(&self, request_id: &str) -> axum::http::response::Builder {
        axum::http::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header("x-accel-buffering", "no")
            .header("request-id", request_id)
            .header("x-request-id", request_id)
    }

    fn insert_request_id_headers(&self, headers: &mut HeaderMap, request_id: &str) {
        if let Ok(value) = HeaderValue::from_str(request_id) {
            headers.insert("request-id", value.clone());
            headers.insert("x-request-id", value);
        }
    }

    fn response_value(&self, error: &PublicError, _request_id: &str) -> Value {
        let (_, google_status) = downstream_status(error.status);
        json!({"error":{"code":error.status.as_u16(),"message":error.message,"status":google_status}})
    }

    fn stream_error_value(&self, error: &PublicError, _request_id: Option<&str>) -> Value {
        json!({"error":{"code":503,"message":error.message,"status":"UNAVAILABLE"}})
    }

    fn render(&self, error: &PublicError, request_id: &str) -> Response {
        let (status, _) = downstream_status(error.status);
        let mut response = (status, Json(self.response_value(error, request_id))).into_response();
        for (name, value) in &error.headers {
            if name.eq_ignore_ascii_case("retry-after")
                && let Ok(value) = HeaderValue::from_str(value)
            {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
        }
        self.insert_request_id_headers(response.headers_mut(), request_id);
        if let Ok(value) = HeaderValue::from_str(request_id) {
            response.headers_mut().insert("x-error-id", value);
        }
        self.insert_should_retry_header(response.headers_mut(), status);
        response
    }

    fn render_stream_event(&self, error: &PublicError, request_id: Option<&str>) -> Bytes {
        let value = self.stream_error_value(error, request_id);
        Bytes::from(format!("data: {value}\n\n"))
    }

    fn error_type(&self, failure: &UpstreamFailure) -> &'static str {
        downstream_status(failure.status.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)).1
    }
}
