//! Anthropic-compatible response envelope helpers.

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};

use crate::common::contracts::errors::PublicError;

#[cfg(test)]
const ID_RANDOM_LEN: usize = 22;

#[cfg(test)]
pub(crate) use crate::common::public_error::{
    PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE, PUBLIC_INVALID_REQUEST_MESSAGE,
    PUBLIC_MODEL_UNAVAILABLE_MESSAGE, PUBLIC_PROCESSING_FAILED_MESSAGE, PUBLIC_RATE_LIMIT_MESSAGE,
    PUBLIC_TEMPORARY_FAILURE_MESSAGE, public_rate_limit_message,
};
pub(crate) use crate::common::public_error::{
    PUBLIC_PROVIDER_NOT_READY_MESSAGE, public_message_with_error_id,
};

fn renderer() -> &'static dyn crate::platform::errors::DownstreamErrorRenderer {
    crate::platform::adapter(crate::platform::Platform::Claude).error_renderer()
}

pub(crate) fn message_id() -> String {
    renderer().new_id(crate::platform::errors::ProtocolIdKind::Message)
}

pub(crate) fn tool_use_id() -> String {
    renderer().new_id(crate::platform::errors::ProtocolIdKind::ToolUse)
}

pub(crate) fn server_tool_use_id() -> String {
    renderer().new_id(crate::platform::errors::ProtocolIdKind::ServerToolUse)
}

pub(crate) fn request_id() -> String {
    renderer().new_id(crate::platform::errors::ProtocolIdKind::Request)
}

pub(crate) fn insert_request_id_headers(headers: &mut HeaderMap, request_id: &str) {
    renderer().insert_request_id_headers(headers, request_id);
}

#[cfg(test)]
pub(crate) const SHOULD_RETRY_HEADER: &str = "x-should-retry";

pub(crate) fn status_is_non_retryable_client_error(status: StatusCode) -> bool {
    renderer().status_is_non_retryable_client_error(status)
}

pub(crate) fn insert_should_retry_header(headers: &mut HeaderMap, status: StatusCode) {
    renderer().insert_should_retry_header(headers, status);
}

pub(crate) fn error_response_with_id(
    status: StatusCode,
    error_type: impl Into<String>,
    message: impl Into<String>,
    request_id: &str,
) -> Response {
    let error = PublicError {
        status,
        error_type: error_type.into(),
        message: message.into(),
        headers: Vec::new(),
    };
    let renderer = renderer();
    crate::diagnostics::capture::record("client_response", Some(request_id), || {
        serde_json::json!({
            "kind": "error",
            "status": status.as_u16(),
            "body": renderer.response_value(&error, request_id),
        })
    });
    renderer.render(&error, request_id)
}

pub(crate) fn error_response_with_id_and_headers(
    status: StatusCode,
    error_type: impl Into<String>,
    message: impl Into<String>,
    request_id: &str,
    extra_headers: impl IntoIterator<Item = (&'static str, String)>,
) -> Response {
    let mut response = error_response_with_id(status, error_type, message, request_id);
    for (name, value) in extra_headers {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

pub(crate) fn error_response(
    status: StatusCode,
    error_type: impl Into<String>,
    message: impl Into<String>,
) -> Response {
    let request_id = request_id();
    error_response_with_id(status, error_type, message, &request_id)
}

pub(crate) fn sse_builder_with_id(request_id: &str) -> axum::http::response::Builder {
    renderer().sse_builder_with_id(request_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_use_anthropic_compatible_shape_without_uuid_hex() {
        let msg = message_id();
        let req = request_id();

        assert!(msg.starts_with("msg_01"));
        assert!(req.starts_with("req_01"));
        assert_eq!(msg.len(), "msg_01".len() + ID_RANDOM_LEN);
        assert_eq!(req.len(), "req_01".len() + ID_RANDOM_LEN);
        assert!(!msg.contains('-'));
        assert!(!req.contains('-'));
    }

    #[test]
    fn tool_ids_use_anthropic_prefixes() {
        let tool = tool_use_id();
        let server = server_tool_use_id();
        assert!(tool.starts_with("toolu_01"));
        assert!(server.starts_with("srvtoolu_01"));
        assert_eq!(tool.len(), "toolu_01".len() + ID_RANDOM_LEN);
        assert_eq!(server.len(), "srvtoolu_01".len() + ID_RANDOM_LEN);
        assert!(
            tool.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        );
    }

    #[test]
    fn request_id_headers_are_inserted_without_overwriting() {
        let mut headers = HeaderMap::new();
        headers.insert("request-id", HeaderValue::from_static("req_existing"));

        insert_request_id_headers(&mut headers, "req_01abc");

        assert_eq!(headers["request-id"], "req_existing");
        assert_eq!(headers["anthropic-request-id"], "req_01abc");
    }

    #[test]
    fn error_responses_mark_only_non_retryable_client_errors() {
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::METHOD_NOT_ALLOWED,
            StatusCode::PAYLOAD_TOO_LARGE,
        ] {
            let response = error_response(status, "invalid_request_error", "nope");
            assert_eq!(
                response.headers()[SHOULD_RETRY_HEADER],
                "false",
                "{status} must not be retried"
            );
        }
        for status in [
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::CONFLICT,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::from_u16(529).unwrap(),
        ] {
            let response = error_response(status, "api_error", "later");
            assert!(
                !response.headers().contains_key(SHOULD_RETRY_HEADER),
                "{status} must stay retryable"
            );
        }
    }

    #[test]
    fn should_retry_header_keeps_explicit_handler_value() {
        let mut headers = HeaderMap::new();
        headers.insert(SHOULD_RETRY_HEADER, HeaderValue::from_static("true"));
        insert_should_retry_header(&mut headers, StatusCode::BAD_REQUEST);
        assert_eq!(headers[SHOULD_RETRY_HEADER], "true");
    }

    #[test]
    fn sse_builder_disables_proxy_buffering() {
        let response = sse_builder_with_id("req_01abc")
            .body(())
            .expect("SSE response should build");

        assert_eq!(response.headers()["x-accel-buffering"], "no");
    }

    #[test]
    fn public_error_messages_do_not_expose_internal_terms() {
        let retry_after_message = public_rate_limit_message(Some(3));
        for message in [
            PUBLIC_TEMPORARY_FAILURE_MESSAGE,
            PUBLIC_PROCESSING_FAILED_MESSAGE,
            PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE,
            PUBLIC_PROVIDER_NOT_READY_MESSAGE,
            PUBLIC_MODEL_UNAVAILABLE_MESSAGE,
            PUBLIC_INVALID_REQUEST_MESSAGE,
            PUBLIC_RATE_LIMIT_MESSAGE,
            retry_after_message.as_str(),
        ] {
            let lower = message.to_ascii_lowercase();
            for forbidden in [
                "pool",
                "credential",
                "account",
                "account",
                "fallback",
                "backup",
                "scheduler",
                "lease",
                "capacity snapshot",
                "service unavailable",
                "upstream",
                "备用",
                "账号",
                "凭据",
                "凭证",
            ] {
                assert!(
                    !public_message_contains_forbidden_term(&lower, forbidden),
                    "public message leaked internal term {forbidden:?}: {message}"
                );
            }
        }
    }

    fn public_message_contains_forbidden_term(lower_message: &str, forbidden: &str) -> bool {
        if forbidden
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return lower_message
                .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                .any(|part| part == forbidden);
        }
        lower_message.contains(forbidden)
    }

    #[test]
    fn retry_after_message_uses_singular_and_plural_units() {
        assert!(public_rate_limit_message(Some(1)).contains("1 second."));
        assert!(public_rate_limit_message(Some(2)).contains("2 seconds."));
        assert_eq!(
            public_rate_limit_message(Some(0)),
            PUBLIC_RATE_LIMIT_MESSAGE
        );
        assert_eq!(public_rate_limit_message(None), PUBLIC_RATE_LIMIT_MESSAGE);
    }
}
