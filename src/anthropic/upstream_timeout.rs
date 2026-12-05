//! Explicitly classified, locally enforced waits for model output.
//!
//! A timer selects the reason; request text and upstream response text never do.
//! The HTTP status can only change before commitment. A committed SSE stream
//! carries the equivalent status inside its terminal error event.

use axum::{
    Json,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use super::inference_attempt_budget::InferenceAttemptBudget;
use super::{envelope, stream::SseEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpstreamTimeoutKind {
    FirstOutput,
    Idle,
    Response,
}

impl std::fmt::Display for UpstreamTimeoutKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for UpstreamTimeoutKind {}

/// Bound the complete local dispatch (including its internal retries and
/// header wait) by the request clock. Polling is skipped once expired, so no
/// fresh account can be sent a request after the caller's budget is spent.
pub(crate) async fn within_first_output_deadline<T>(
    budget: &InferenceAttemptBudget,
    future: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let Some(deadline) = budget.first_output_deadline() else {
        return future.await;
    };
    if deadline <= std::time::Instant::now() {
        return Err(UpstreamTimeoutKind::FirstOutput.into());
    }
    tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), future)
        .await
        .map_err(|_| anyhow::Error::from(UpstreamTimeoutKind::FirstOutput))?
}

impl UpstreamTimeoutKind {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::FirstOutput => "upstream_first_output_timeout",
            Self::Idle => "upstream_idle_timeout",
            Self::Response => "upstream_response_timeout",
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::FirstOutput => {
                "The model did not produce any content before the first-output deadline. Please try again."
            }
            Self::Idle => {
                "The model response stopped producing data before it completed. Please try again."
            }
            Self::Response => {
                "The model response exceeded the response deadline. Please try again."
            }
        }
    }

    pub(crate) fn error_body(self, request_id: Option<&str>, stream: bool) -> Value {
        let message = request_id
            .map(|id| envelope::public_message_with_error_id(self.message(), id))
            .unwrap_or_else(|| self.message().to_string());
        let mut body = json!({
            "type": "error",
            "error": {
                // Preserve the established SDK retry signal for a committed
                // stream while communicating its real gateway timeout status.
                "type": if stream { "overloaded_error" } else { "api_error" },
                "status": StatusCode::GATEWAY_TIMEOUT.as_u16(),
                "code": self.code(),
                // This deadline is enforced locally. It is not authoritative
                // upstream content-filter evidence or a billable refusal.
                "source": "local",
                "tags": ["local_timeout", self.code()],
                "message": message,
            },
        });
        if let Some(request_id) = request_id {
            body["request_id"] = json!(request_id);
        }
        body
    }

    pub(crate) fn response(self, request_id: &str) -> Response {
        let body = self.error_body(Some(request_id), false);
        crate::diagnostics::capture::record(
            "client_response",
            Some(request_id),
            || json!({"kind":"error", "status":504, "body":body}),
        );
        let mut response = (StatusCode::GATEWAY_TIMEOUT, Json(body)).into_response();
        envelope::insert_request_id_headers(response.headers_mut(), request_id);
        response
            .headers_mut()
            .insert("x-error-code", HeaderValue::from_static(self.code()));
        response
            .headers_mut()
            .insert("x-error-source", HeaderValue::from_static("local"));
        response
    }

    pub(crate) fn sse_event(self, request_id: Option<&str>) -> SseEvent {
        SseEvent::new("error", self.error_body(request_id, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exhausted_shared_deadline_does_not_poll_a_fresh_send() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let budget = InferenceAttemptBudget::new(4);
        budget.set_first_output_deadline_after(1);
        tokio::time::sleep(std::time::Duration::from_millis(1010)).await;
        let sends = AtomicUsize::new(0);
        let result = within_first_output_deadline(&budget, async {
            sends.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert_eq!(
            result.unwrap_err().downcast_ref::<UpstreamTimeoutKind>(),
            Some(&UpstreamTimeoutKind::FirstOutput)
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn explicit_upstream_timeouts_return_http_504_and_reason_without_raw_text() {
        for kind in [
            UpstreamTimeoutKind::FirstOutput,
            UpstreamTimeoutKind::Idle,
            UpstreamTimeoutKind::Response,
        ] {
            let response = kind.response("req_timeout");
            assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
            assert_eq!(response.headers()["x-error-code"], kind.code());
            assert_eq!(response.headers()["request-id"], "req_timeout");
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error"]["status"], 504);
            assert_eq!(body["error"]["code"], kind.code());
            assert_eq!(body["error"]["source"], "local");
            assert_eq!(body["error"]["tags"][0], "local_timeout");
            assert_eq!(body["request_id"], "req_timeout");
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(kind.message())
            );
        }
    }

    #[test]
    fn explicit_upstream_timeout_sse_preserves_retry_type_and_status() {
        let event = UpstreamTimeoutKind::FirstOutput.sse_event(Some("req_timeout"));
        assert_eq!(event.event, "error");
        assert_eq!(event.data["error"]["type"], "overloaded_error");
        assert_eq!(event.data["error"]["status"], 504);
        assert_eq!(event.data["error"]["code"], "upstream_first_output_timeout");
        assert_eq!(event.data["error"]["source"], "local");
        assert!(event.data.get("usage").is_none());
    }
}
