use std::time::Duration;

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use bytes::Bytes;
use serde::Serialize;

use crate::common::contracts::errors::{ErrorClassifierConfig, PublicError, UpstreamFailure};
use crate::common::upstream_error::RawUpstreamError;
use crate::platform::errors::{DownstreamErrorRenderer, ProtocolIdKind, UpstreamErrorClassifier};

const ID_ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const ID_RANDOM_LEN: usize = 22;

fn random_anthropic_id(prefix: &str) -> String {
    let mut id = String::with_capacity(prefix.len() + 3 + ID_RANDOM_LEN);
    id.push_str(prefix);
    id.push_str("_01");
    for _ in 0..ID_RANDOM_LEN {
        id.push(ID_ALPHABET[fastrand::usize(..ID_ALPHABET.len())] as char);
    }
    id
}

pub(crate) fn sse_builder_with_id(request_id: &str) -> axum::http::response::Builder {
    axum::http::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .header("x-accel-buffering", "no")
        .header("request-id", request_id)
        .header("anthropic-request-id", request_id)
}

pub(crate) const EXTERNAL_IMAGE_TOO_LARGE_MESSAGE: &str =
    "external upstream rejected the request because an image exceeds the size limit";

pub(crate) fn success_response_looks_like_error_body(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    value
        .get("type")
        .and_then(|value| value.as_str())
        .is_some_and(|value| value == "error")
        || value.get("error").is_some_and(|error| {
            error.is_object()
                && (error.get("message").is_some()
                    || error
                        .get("type")
                        .and_then(|value| value.as_str())
                        .is_some_and(|value| value.ends_with("_error")))
        })
}

pub(crate) fn external_error_message_indicates_model_unavailable(lower_message: &str) -> bool {
    lower_message.contains("model_not_found")
        || lower_message.contains("failed to get available channel for model")
        || lower_message.contains("no available channel")
        || lower_message.contains("model is unavailable")
        || lower_message.contains("requested model is not available")
        || lower_message.contains("model is not available")
        || lower_message.contains("model is not supported in this region")
        || lower_message.contains("model is not available for this account")
        || lower_message.contains("model is not available for this endpoint")
}

/// Anthropic 官方格式的"模型不存在"：`{"type":"error","error":{"type":"not_found_error",
/// "message":"model: claude-xxx"}}`。正文里没有 invalid/unknown model 之类的关键字，
/// 不单独识别就会被当成裸 404 去逐个账号重试。
pub(crate) fn external_error_body_is_anthropic_model_not_found(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let error = value.get("error").unwrap_or(&value);
    error.get("type").and_then(serde_json::Value::as_str) == Some("not_found_error")
        && error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|message| {
                message
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("model:")
            })
}

pub(crate) fn external_error_message_indicates_invalid_model(lower_message: &str) -> bool {
    lower_message.contains("invalid model")
        || lower_message.contains("invalid_model_id")
        || lower_message.contains("invalid_model")
        || lower_message.contains("model not found")
        || lower_message.contains("model_not_found")
        || lower_message.contains("unsupported model")
        || lower_message.contains("unknown model")
        || lower_message.contains("not available for this endpoint")
}

pub(crate) fn external_error_message_indicates_image_too_large(lower_message: &str) -> bool {
    lower_message.contains("image_size_exceeded") || lower_message.contains("image exceeds")
}

pub(crate) fn external_error_message_indicates_payload_too_large(lower_message: &str) -> bool {
    lower_message.contains("content_length_exceeds_threshold")
        || lower_message.contains("request payload is too large")
        || lower_message.contains("payload is too large")
        || lower_message.contains("request body is too large")
        || lower_message.contains("content length exceeded")
}

pub(crate) fn external_error_message_indicates_context_window_full(lower_message: &str) -> bool {
    lower_message.contains("context window is full")
        || lower_message.contains("input is too long")
        || lower_message.contains("prompt is too long")
}

pub(crate) fn classified_external_error(
    status: StatusCode,
    message: &'static str,
    retryable: bool,
    auto_disable_reason: Option<&'static str>,
    cooldown: Option<(Duration, &'static str)>,
) -> UpstreamFailure {
    UpstreamFailure {
        status: Some(status),
        message: message.to_string(),
        retryable,
        auto_disable_reason: auto_disable_reason.map(str::to_string),
        cooldown: cooldown.map(|(duration, reason)| (duration, reason.to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    }
}

pub(crate) fn classify_external_error(
    status: StatusCode,
    body: Bytes,
    headers: HeaderMap,
    config: &ErrorClassifierConfig,
    retry_after: Option<Duration>,
) -> UpstreamFailure {
    let raw_upstream_error = RawUpstreamError::from_bytes(
        "account",
        Some(status.as_u16()),
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        &body,
    );
    let lower = String::from_utf8_lossy(&body).to_ascii_lowercase();
    if lower.contains("too many requests")
        || lower.contains("service_request_rate_exceeded")
        || lower.contains("rate limit")
        || lower.contains("ratelimit")
    {
        return classified_external_error(
            status,
            "external upstream rate limited the request",
            true,
            None,
            Some((
                account_cooldown_duration(retry_after, config.rate_limit_cooldown_secs),
                "rate_limit",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if lower.contains("database is locked") || lower.contains("sqlite_busy") {
        return classified_external_error(
            status,
            "external upstream database was busy",
            true,
            None,
            Some((
                account_cooldown_duration(retry_after, config.server_error_cooldown_secs),
                "database_busy",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if lower.contains("invalid token") {
        return classified_external_error(
            status,
            "external upstream rejected authentication",
            true,
            Some("auth_error"),
            Some((
                account_cooldown_duration(retry_after, config.protocol_error_cooldown_secs),
                "auth_error",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if lower.contains("channel affinity") && lower.contains("disabled") {
        return classified_external_error(
            status,
            "external upstream channel is disabled",
            true,
            Some("channel_disabled"),
            Some((
                account_cooldown_duration(retry_after, config.protocol_error_cooldown_secs),
                "channel_disabled",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if external_error_message_indicates_model_unavailable(&lower)
        || (status == StatusCode::NOT_FOUND
            && (external_error_message_indicates_invalid_model(&lower)
                || external_error_body_is_anthropic_model_not_found(&body)))
    {
        return classified_external_error(
            status,
            "external upstream model is unavailable",
            true,
            None,
            config.model_unavailable_cooldown_enabled.then(|| {
                (
                    account_cooldown_duration(retry_after, config.model_unavailable_cooldown_secs),
                    "model_unavailable",
                )
            }),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status == StatusCode::BAD_REQUEST {
        let message = if external_error_message_indicates_image_too_large(&lower) {
            EXTERNAL_IMAGE_TOO_LARGE_MESSAGE
        } else if external_error_message_indicates_payload_too_large(&lower) {
            "external upstream rejected the request because the request payload is too large"
        } else if external_error_message_indicates_context_window_full(&lower) {
            "external upstream rejected the request because the prompt is too long"
        } else {
            "external upstream rejected the request"
        };
        return classified_external_error(status, message, false, None, None)
            .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return classified_external_error(
            status,
            "external upstream rate limited the request",
            true,
            None,
            Some((
                account_cooldown_duration(retry_after, config.rate_limit_cooldown_secs),
                "rate_limit",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        let reason = if lower.contains("suspended")
            || lower.contains("risk")
            || lower.contains("locked")
            || lower.contains("security precaution")
        {
            "security_lock"
        } else {
            "auth_error"
        };
        return classified_external_error(
            status,
            "external upstream rejected account authorization",
            true,
            Some(reason),
            Some((
                account_cooldown_duration(retry_after, config.protocol_error_cooldown_secs),
                reason,
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status.as_u16() == 402
        || lower.contains("quota")
        || lower.contains("insufficient credit")
        || lower.contains("insufficient balance")
        || lower.contains("billing")
        || lower.contains("payment required")
        || lower.contains("no credit")
        || lower.contains("not enough credit")
    {
        return classified_external_error(
            status,
            "external upstream quota is unavailable",
            true,
            Some("quota_exhausted"),
            Some((
                account_cooldown_duration(retry_after, config.rate_limit_cooldown_secs),
                "quota_exhausted",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
        return classified_external_error(
            status,
            "external upstream server was temporarily unavailable",
            true,
            None,
            Some((
                account_cooldown_duration(retry_after, config.server_error_cooldown_secs),
                "server_error",
            )),
        )
        .with_raw_upstream_error(Some(raw_upstream_error));
    }
    // 正文没指明模型问题的裸 404，多半是该账号的服务地址或路径配错，换个账号就能成功。
    // 标为可重试只是把是否换号交还给 retryStatusCodes（默认含 404）；不写冷却、不自动禁用，
    // 避免请求本身引用了不存在的资源时误伤账号，降权只靠被动质量采样。
    let retryable = status == StatusCode::NOT_FOUND;
    classified_external_error(
        status,
        "external upstream returned an unexpected error",
        retryable,
        None,
        None,
    )
    .with_raw_upstream_error(Some(raw_upstream_error))
}

pub(crate) fn error_type_for_external_error(err: &UpstreamFailure) -> String {
    if let Some(reason) = err.auto_disable_reason.as_deref() {
        return reason.to_string();
    }
    let lower_message = err.message.to_ascii_lowercase();
    if external_error_message_indicates_model_unavailable(&lower_message)
        || (err.status == Some(StatusCode::NOT_FOUND)
            && external_error_message_indicates_invalid_model(&lower_message))
    {
        return "model_unavailable".to_string();
    }
    if let Some((_, reason)) = err.cooldown.as_ref().filter(|(_, reason)| {
        reason == "rate_limit"
            || reason == "database_busy"
            || reason == "model_unavailable"
            || reason == "model_mapping_miss"
            || reason == "server_error"
            || reason == "protocol_error"
            || reason.starts_with("network_error")
            || reason == "inference_attempt_limit"
            || reason == "inference_attempt_reserved_for_fallback"
            || reason == "downstream_committed"
    }) {
        return reason
            .split_whitespace()
            .next()
            .unwrap_or("account_error")
            .to_string();
    }
    match err.status {
        Some(StatusCode::TOO_MANY_REQUESTS) => "rate_limit",
        Some(status) if status.is_server_error() => "server_error",
        Some(StatusCode::BAD_REQUEST) => "bad_request",
        _ => "account_error",
    }
    .to_string()
}

pub(crate) fn anthropic_error_type_for_external_error(err: &UpstreamFailure) -> &'static str {
    match err.status {
        Some(StatusCode::BAD_REQUEST) => "invalid_request_error",
        Some(StatusCode::UNAUTHORIZED) => "authentication_error",
        Some(StatusCode::FORBIDDEN) => "permission_error",
        Some(StatusCode::TOO_MANY_REQUESTS) => "rate_limit_error",
        Some(status) if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
            "api_error"
        }
        _ => match error_type_for_external_error(err).as_str() {
            "rate_limit" => "rate_limit_error",
            "bad_request" => "invalid_request_error",
            "auth_error" => "authentication_error",
            "security_lock" => "permission_error",
            _ => "api_error",
        },
    }
}

pub(crate) fn external_stream_payload_is_error(
    explicit_error_event: bool,
    value: &serde_json::Value,
) -> bool {
    value
        .get("type")
        .and_then(|value| value.as_str())
        .is_some_and(|value| value == "error")
        || (explicit_error_event
            && value.get("error").is_some_and(|error| {
                error.is_object() || error.as_str().is_some_and(|value| !value.is_empty())
            }))
}

fn account_cooldown_duration(
    retry_after: Option<Duration>,
    default_cooldown_secs: u64,
) -> Duration {
    retry_after.unwrap_or_else(|| Duration::from_secs(default_cooldown_secs.max(1)))
}

impl UpstreamErrorClassifier for super::ClaudeAdapter {
    fn event_may_be_error(&self, event: &[u8]) -> bool {
        std::str::from_utf8(event)
            .is_ok_and(|text| text.contains("error") || text.contains("Error"))
    }

    fn classify(
        &self,
        status: StatusCode,
        body: Bytes,
        headers: HeaderMap,
        config: &ErrorClassifierConfig,
        retry_after: Option<Duration>,
    ) -> UpstreamFailure {
        classify_external_error(status, body, headers, config, retry_after)
    }

    fn success_body_is_error(&self, body: &[u8]) -> bool {
        success_response_looks_like_error_body(body)
    }

    fn stream_payload_is_error(
        &self,
        explicit_error_event: bool,
        value: &serde_json::Value,
    ) -> bool {
        external_stream_payload_is_error(explicit_error_event, value)
    }

    fn model_unavailable(&self, lower_message: &str) -> bool {
        external_error_message_indicates_model_unavailable(lower_message)
    }

    fn invalid_model(&self, lower_message: &str) -> bool {
        external_error_message_indicates_invalid_model(lower_message)
    }

    fn route_error_type(&self, failure: &UpstreamFailure) -> String {
        error_type_for_external_error(failure)
    }
}

#[derive(Serialize)]
struct ErrorResponseBody<'a> {
    #[serde(rename = "type")]
    response_type: &'static str,
    error: ErrorResponseDetail<'a>,
    request_id: &'a str,
}

#[derive(Serialize)]
struct ErrorResponseDetail<'a> {
    #[serde(rename = "type")]
    error_type: &'a str,
    message: &'a str,
}

impl DownstreamErrorRenderer for super::ClaudeAdapter {
    fn new_id(&self, kind: ProtocolIdKind) -> String {
        random_anthropic_id(match kind {
            ProtocolIdKind::Message => "msg",
            ProtocolIdKind::ToolUse => "toolu",
            ProtocolIdKind::ServerToolUse => "srvtoolu",
            ProtocolIdKind::Request => "req",
        })
    }

    fn status_is_non_retryable_client_error(&self, status: StatusCode) -> bool {
        status_is_non_retryable_client_error(status)
    }

    fn insert_should_retry_header(&self, headers: &mut HeaderMap, status: StatusCode) {
        insert_should_retry_header(headers, status);
    }

    fn sse_builder_with_id(&self, request_id: &str) -> axum::http::response::Builder {
        sse_builder_with_id(request_id)
    }

    fn response_value(&self, error: &PublicError, request_id: &str) -> serde_json::Value {
        self.stream_error_value(error, Some(request_id))
    }

    fn stream_error_value(
        &self,
        error: &PublicError,
        request_id: Option<&str>,
    ) -> serde_json::Value {
        let mut value = serde_json::json!({
            "type": "error",
            "error": {"type": error.error_type, "message": error.message},
        });
        if let Some(request_id) = request_id {
            value["request_id"] = serde_json::Value::String(request_id.to_string());
        }
        value
    }

    fn insert_request_id_headers(&self, headers: &mut HeaderMap, request_id: &str) {
        insert_request_id_headers(headers, request_id);
    }

    fn render(&self, error: &PublicError, request_id: &str) -> Response {
        let body = ErrorResponseBody {
            response_type: "error",
            error: ErrorResponseDetail {
                error_type: &error.error_type,
                message: &error.message,
            },
            request_id,
        };
        let mut response = (error.status, Json(body)).into_response();
        insert_request_id_headers(response.headers_mut(), request_id);
        insert_should_retry_header(response.headers_mut(), error.status);
        for (name, value) in &error.headers {
            if let Ok(value) = HeaderValue::from_str(value) {
                response.headers_mut().insert(*name, value);
            }
        }
        response
    }

    fn render_stream_event(&self, error: &PublicError, request_id: Option<&str>) -> Bytes {
        let value = self.stream_error_value(error, request_id);
        Bytes::from(format!("event: error\ndata: {value}\n\n"))
    }

    fn error_type(&self, failure: &UpstreamFailure) -> &'static str {
        anthropic_error_type_for_external_error(failure)
    }
}

pub(crate) fn insert_request_id_headers(headers: &mut HeaderMap, request_id: &str) {
    let Ok(value) = HeaderValue::from_str(request_id) else {
        return;
    };
    if !headers.contains_key("request-id") {
        headers.insert("request-id", value.clone());
    }
    if !headers.contains_key("anthropic-request-id") {
        headers.insert("anthropic-request-id", value);
    }
}

/// Header the Anthropic API and its SDKs use to override the status-based retry decision.
pub(crate) const SHOULD_RETRY_HEADER: &str = "x-should-retry";

/// Client errors that repeat identically on retry. The Anthropic API marks these with
/// `x-should-retry: false`; without it Claude Code keeps retrying (for example a 401 for
/// about ten attempts). 408, 409, 429 and 5xx stay retryable and are left untouched.
pub(crate) fn status_is_non_retryable_client_error(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::UNAUTHORIZED
            | StatusCode::PAYMENT_REQUIRED
            | StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::UNPROCESSABLE_ENTITY
    )
}

/// Adds `x-should-retry: false` to non-retryable client errors unless a handler already set it.
pub(crate) fn insert_should_retry_header(headers: &mut HeaderMap, status: StatusCode) {
    if status_is_non_retryable_client_error(status) && !headers.contains_key(SHOULD_RETRY_HEADER) {
        headers.insert(SHOULD_RETRY_HEADER, HeaderValue::from_static("false"));
    }
}

#[cfg(test)]
mod renderer_tests {
    use super::*;

    #[tokio::test]
    async fn http_error_body_preserves_field_order_and_escaping() {
        let error = PublicError {
            status: StatusCode::BAD_REQUEST,
            error_type: "invalid_request_error".to_string(),
            message: "中文\"\n\\正文".to_string(),
            headers: vec![("x-error-id", "err_01body".to_string())],
        };
        let renderer = super::super::ClaudeAdapter;
        let response = renderer.render(&error, "req_01body");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(response.headers()["request-id"], "req_01body");
        assert_eq!(response.headers()["anthropic-request-id"], "req_01body");
        assert_eq!(response.headers()[SHOULD_RETRY_HEADER], "false");
        assert_eq!(response.headers()["x-error-id"], "err_01body");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let expected = r#"{"type":"error","error":{"type":"invalid_request_error","message":"中文\"\n\\正文"},"request_id":"req_01body"}"#;
        assert_eq!(body.as_ref(), expected.as_bytes());
        assert_eq!(
            renderer.response_value(&error, "req_01body"),
            serde_json::from_str::<serde_json::Value>(expected).unwrap()
        );
    }
}
