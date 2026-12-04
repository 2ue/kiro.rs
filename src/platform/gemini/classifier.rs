use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, header};
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::errors::{ErrorClassifierConfig, UpstreamFailure};
use crate::common::upstream_error::RawUpstreamError;
use crate::platform::errors::UpstreamErrorClassifier;

const MAX_RETRY_DELAY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MIN_RETRY_DELAY: Duration = Duration::from_millis(1);
const RESOURCE_REQUEST: &str = "external request references an unavailable project resource";
const AUTH: &str = "external upstream rejected account authentication";
const SECURITY: &str = "external upstream account access is restricted";
const QUOTA: &str = "external upstream account quota is exhausted";
const RATE: &str = "external upstream rate limited the request";
const CHANNEL: &str = "external upstream channel is disabled";
const MODEL: &str = "external upstream model is unavailable";
const CONTEXT: &str = "external upstream rejected the request because the prompt is too long";
const BAD_REQUEST: &str = "external upstream rejected the request";
const SERVER: &str = "external upstream server was temporarily unavailable";
const OTHER: &str = "external upstream returned an unexpected error";

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiUpstreamErrorClassifier;

struct GoogleError<'a> {
    code: Option<StatusCode>,
    status: &'a str,
    message: &'a str,
    details: &'a [Value],
}

impl<'a> GoogleError<'a> {
    fn from_value(value: &'a Value) -> Option<Self> {
        let error = value.get("error")?.as_object()?;
        Some(Self {
            code: error
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|code| u16::try_from(code).ok())
                .and_then(|code| StatusCode::from_u16(code).ok())
                .filter(|code| code.is_client_error() || code.is_server_error()),
            status: error.get("status").and_then(Value::as_str).unwrap_or(""),
            message: error.get("message").and_then(Value::as_str).unwrap_or(""),
            details: error
                .get("details")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        })
    }

    fn has_reason(&self, reason: &str) -> bool {
        self.details.iter().any(|detail| {
            detail_type(detail, "google.rpc.ErrorInfo")
                && detail.get("reason").and_then(Value::as_str) == Some(reason)
        })
    }

    fn retry_delay(&self) -> Option<Duration> {
        self.details.iter().find_map(|detail| {
            detail_type(detail, "google.rpc.RetryInfo")
                .then(|| detail.get("retryDelay").and_then(Value::as_str))
                .flatten()
                .and_then(parse_retry_delay)
        })
    }
}

fn detail_type(value: &Value, name: &str) -> bool {
    value
        .get("@type")
        .and_then(Value::as_str)
        .is_some_and(|kind| {
            kind == name || kind.rsplit_once('/').is_some_and(|(_, tail)| tail == name)
        })
}

fn bounded_delay(duration: Duration) -> Duration {
    duration.clamp(MIN_RETRY_DELAY, MAX_RETRY_DELAY)
}

pub(crate) fn parse_retry_delay(value: &str) -> Option<Duration> {
    let value = value.trim();
    let (number, scale) = value
        .strip_suffix("ms")
        .map(|number| (number, 1_000_000u128))
        .or_else(|| {
            value
                .strip_suffix('s')
                .map(|number| (number, 1_000_000_000u128))
        })?;
    parse_decimal_delay(number, scale)
}

fn parse_decimal_delay(number: &str, scale: u128) -> Option<Duration> {
    if number.is_empty() || number.len() > 128 {
        return None;
    }
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (number.contains('.') && fraction.is_empty())
    {
        return None;
    }
    let whole = whole.bytes().fold(0u128, |value, byte| {
        value
            .saturating_mul(10)
            .saturating_add(u128::from(byte - b'0'))
    });
    let mut fraction_nanos = 0u128;
    let mut unit = scale;
    for digit in fraction.bytes() {
        unit /= 10;
        if unit == 0 {
            break;
        }
        fraction_nanos += u128::from(digit - b'0') * unit;
    }
    let nanos = whole
        .saturating_mul(scale)
        .saturating_add(fraction_nanos)
        .min(MAX_RETRY_DELAY.as_nanos());
    Some(bounded_delay(Duration::from_nanos(nanos as u64)))
}

fn header_retry_delay(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Some(duration) = parse_decimal_delay(value, 1_000_000_000) {
        return Some(duration);
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let duration = date
        .with_timezone(&chrono::Utc)
        .signed_duration_since(chrono::Utc::now())
        .to_std()
        .unwrap_or(Duration::ZERO);
    Some(bounded_delay(duration))
}

fn cooldown(
    error: Option<&GoogleError<'_>>,
    retry_after: Option<Duration>,
    headers: &HeaderMap,
    default_secs: u64,
    reason: &'static str,
) -> (Duration, String) {
    let duration = error
        .and_then(GoogleError::retry_delay)
        .or(retry_after)
        .or_else(|| header_retry_delay(headers))
        .unwrap_or_else(|| Duration::from_secs(default_secs.max(1)));
    (bounded_delay(duration), reason.to_string())
}

fn failure(
    status: StatusCode,
    message: &'static str,
    retryable: bool,
    auto_disable_reason: Option<&'static str>,
    cooldown: Option<(Duration, String)>,
    raw: RawUpstreamError,
) -> UpstreamFailure {
    UpstreamFailure {
        status: Some(status),
        message: message.to_string(),
        retryable,
        auto_disable_reason: auto_disable_reason.map(str::to_string),
        cooldown,
        protocol_error: None,
        raw_upstream_error: Some(raw),
    }
}

impl UpstreamErrorClassifier for GeminiUpstreamErrorClassifier {
    fn success_error_failure(
        &self,
        status: StatusCode,
        body: &Bytes,
        headers: &HeaderMap,
        config: &ErrorClassifierConfig,
        retry_after: Option<Duration>,
    ) -> Option<UpstreamFailure> {
        (status.is_success() && self.success_body_is_error(body))
            .then(|| self.classify(status, body.clone(), headers.clone(), config, retry_after))
    }
    fn is_client_request_error(&self, failure: &UpstreamFailure) -> bool {
        matches!(
            failure.status.map(|status| status.as_u16()),
            Some(400 | 403 | 404)
        ) && matches!(
            failure.message.as_str(),
            RESOURCE_REQUEST | CONTEXT | BAD_REQUEST
        ) && !failure.retryable
            && failure.auto_disable_reason.is_none()
            && failure.cooldown.is_none()
            && failure.protocol_error.is_none()
    }
    fn model_precheck_rejects(&self, _enabled_accounts: usize, accepts_model: bool) -> bool {
        !accepts_model
    }
    fn model_precheck_uses_public_diagnostics(&self) -> bool {
        true
    }
    fn model_precheck_public_message(&self, _requested_model: &str) -> String {
        crate::common::public_error::PUBLIC_MODEL_UNAVAILABLE_MESSAGE.to_string()
    }
    fn retry_status_policy_applies(&self, failure: &UpstreamFailure) -> bool {
        failure.status == Some(StatusCode::NOT_FOUND)
            && failure.message == OTHER
            && failure.auto_disable_reason.is_none()
            && failure.cooldown.is_none()
            && failure.protocol_error.is_none()
    }
    fn event_may_be_error(&self, _event: &[u8]) -> bool {
        // JSON permits escaped property names; a substring prefilter would skip real errors.
        true
    }

    fn classify(
        &self,
        status: StatusCode,
        body: Bytes,
        headers: HeaderMap,
        config: &ErrorClassifierConfig,
        retry_after: Option<Duration>,
    ) -> UpstreamFailure {
        let raw = RawUpstreamError::from_bytes(
            "account",
            Some(status.as_u16()),
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            &body,
        );
        let value = serde_json::from_slice::<Value>(&body).ok();
        let error = value.as_ref().and_then(GoogleError::from_value);
        let fallback = String::from_utf8_lossy(&body);
        let lower = error
            .as_ref()
            .map(|error| error.message)
            .unwrap_or(&fallback)
            .to_ascii_lowercase();
        let status = if status.is_success() {
            error
                .as_ref()
                .and_then(|error| error.code)
                .unwrap_or(status)
        } else {
            status
        };
        let google_status = error.as_ref().map(|error| error.status).unwrap_or("");
        let make = |message, retryable, disable, delay| {
            failure(status, message, retryable, disable, delay, raw.clone())
        };
        if matches!(status.as_u16(), 400 | 403 | 404)
            && (lower.contains("cachedcontents/") || lower.contains("files/"))
        {
            return make(RESOURCE_REQUEST, false, None, None);
        }
        if status == StatusCode::BAD_REQUEST
            && (error
                .as_ref()
                .is_some_and(|error| error.has_reason("API_KEY_INVALID"))
                || lower.contains("api key not valid"))
        {
            return make(AUTH, true, Some("auth_error"), None);
        }
        if status == StatusCode::FORBIDDEN {
            return if ["leaked", "denied access", "suspended"]
                .iter()
                .any(|word| lower.contains(word))
            {
                make(SECURITY, true, Some("security_lock"), None)
            } else {
                make(AUTH, true, Some("auth_error"), None)
            };
        }
        if status.as_u16() == 402
            || (google_status == "RESOURCE_EXHAUSTED"
                && ["prepay", "credit", "billing"]
                    .iter()
                    .any(|word| lower.contains(word)))
        {
            return make(QUOTA, true, Some("quota_exhausted"), None);
        }
        if status == StatusCode::TOO_MANY_REQUESTS || google_status == "RESOURCE_EXHAUSTED" {
            return make(
                RATE,
                true,
                None,
                Some(cooldown(
                    error.as_ref(),
                    retry_after,
                    &headers,
                    config.rate_limit_cooldown_secs,
                    "rate_limit",
                )),
            );
        }
        if status == StatusCode::BAD_REQUEST && google_status == "FAILED_PRECONDITION" {
            return make(CHANNEL, true, Some("channel_disabled"), None);
        }
        if status == StatusCode::NOT_FOUND && is_model_unavailable(&lower) {
            return make(
                MODEL,
                true,
                None,
                config.model_unavailable_cooldown_enabled.then(|| {
                    cooldown(
                        error.as_ref(),
                        retry_after,
                        &headers,
                        config.model_unavailable_cooldown_secs,
                        "model_unavailable",
                    )
                }),
            );
        }
        if status == StatusCode::BAD_REQUEST {
            return make(
                if lower.contains("exceeds the maximum number of tokens")
                    || lower.contains("input token count")
                {
                    CONTEXT
                } else {
                    BAD_REQUEST
                },
                false,
                None,
                None,
            );
        }
        if matches!(status.as_u16(), 500 | 503 | 504 | 499 | 408) {
            return make(
                SERVER,
                true,
                None,
                Some(cooldown(
                    error.as_ref(),
                    retry_after,
                    &headers,
                    config.server_error_cooldown_secs,
                    "server_error",
                )),
            );
        }
        make(OTHER, false, None, None)
    }

    fn success_body_is_error(&self, body: &[u8]) -> bool {
        serde_json::from_slice::<Value>(body)
            .is_ok_and(|value| value.get("error").is_some_and(Value::is_object))
    }

    fn stream_payload_is_error(&self, explicit_error_event: bool, value: &Value) -> bool {
        explicit_error_event || value.get("error").is_some_and(Value::is_object)
    }

    fn model_unavailable(&self, lower_message: &str) -> bool {
        lower_message == MODEL || is_model_unavailable(lower_message)
    }

    fn invalid_model(&self, lower_message: &str) -> bool {
        self.model_unavailable(lower_message)
    }

    fn route_error_type(&self, failure: &UpstreamFailure) -> String {
        if let Some(reason) = failure.auto_disable_reason.as_deref() {
            return reason.to_string();
        }
        if let Some((_, reason)) = failure.cooldown.as_ref() {
            return reason.to_string();
        }
        if failure.protocol_error.is_some() {
            return "protocol_error".to_string();
        }
        match failure.message.as_str() {
            RESOURCE_REQUEST | CONTEXT | BAD_REQUEST => "bad_request",
            MODEL => "model_unavailable",
            RATE => "rate_limit",
            SERVER => "server_error",
            OTHER => "upstream_error",
            _ => "upstream_error",
        }
        .to_string()
    }
}

fn is_model_unavailable(lower: &str) -> bool {
    lower.contains("models/") && (lower.contains("not found") || lower.contains("is not supported"))
}
