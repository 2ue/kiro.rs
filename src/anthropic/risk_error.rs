//! Stable, public refusal reasons. No credential identifiers or raw error bodies.
use super::{envelope, request_screening::ScreeningHit};
use crate::kiro::model::events::MetadataEvent;
use axum::{
    Json,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const DETAIL_PREFIX: &str = "upstream_refusal_policy_blocked:";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RiskError {
    pub code: String,
    pub source: String,
    pub tags: Vec<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_ids: Vec<String>,
}

impl RiskError {
    pub fn from_metadata(metadata: &MetadataEvent) -> Self {
        let (code, message) = if metadata.model_access_restricted() {
            ("model_access_restricted".into(), "Your access to this model is restricted. You can continue using other available models.".into())
        } else {
            let category = metadata
                .stop_details
                .as_ref()
                .and_then(|d| d.refusal.as_ref())
                .and_then(|r| r.category.as_deref())
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 64
                        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                });
            if let Some(category) = category {
                (
                    format!("upstream_{}", category.to_ascii_lowercase()),
                    format!(
                        "The upstream refused this conversation (category: {category}). The selected model cannot continue this conversation."
                    ),
                )
            } else if metadata.selected_model_cannot_continue() {
                (
                    "selected_model_cannot_continue".into(),
                    "The selected model cannot continue this conversation.".into(),
                )
            } else if !metadata.matched_error_markers.is_empty() {
                (
                    "configured_upstream_risk_marker".into(),
                    "The upstream returned an error matching a configured risk marker.".into(),
                )
            } else {
                (
                    "content_filtered".into(),
                    "The upstream stopped generation with CONTENT_FILTERED.".into(),
                )
            }
        };
        Self {
            tags: vec![
                "upstream_error".into(),
                format!(
                    "upstream:{}",
                    code.strip_prefix("upstream_").unwrap_or(&code)
                ),
            ],
            source: "upstream".into(),
            code,
            message,
            rule_ids: vec![],
        }
    }

    pub fn with_policy_stop(mut self, stopped: bool) -> Self {
        if stopped {
            self.tags.push("policy:request_stopped".into());
            self.message
                .push_str(" This request was stopped by the refusal protection policy.");
        }
        self
    }

    /// Explicit upstream policy stops and subsequent blocked-session requests
    /// can opt into this contract. Other local and upstream errors are unchanged.
    pub fn with_non_retryable_request(mut self, enabled: bool) -> Self {
        if enabled
            && self.qualifies_for_non_retryable_request()
            && !self
                .tags
                .iter()
                .any(|tag| tag == "policy:non_retryable_request")
        {
            self.tags.push("policy:non_retryable_request".into());
        }
        self
    }

    pub fn is_non_retryable_request(&self) -> bool {
        (self.qualifies_for_non_retryable_request() || self.is_initial_local_interception())
            && self
                .tags
                .iter()
                .any(|tag| tag == "policy:non_retryable_request")
    }

    /// Enabling upstream refusal handling alone leaves initial local responses
    /// unchanged; local interception has a separate opt-in response contract.
    pub fn with_non_retryable_local_interception(mut self, enabled: bool) -> Self {
        if enabled
            && self.is_initial_local_interception()
            && !self
                .tags
                .iter()
                .any(|tag| tag == "policy:non_retryable_request")
        {
            self.tags.push("policy:non_retryable_request".into());
        }
        self
    }

    fn is_initial_local_interception(&self) -> bool {
        self.source == "local"
            && matches!(
                self.code.as_str(),
                "local_screening_rule_blocked" | "local_reasoning_extraction_blocked"
            )
    }

    fn qualifies_for_non_retryable_request(&self) -> bool {
        (self.source == "upstream" && self.tags.iter().any(|tag| tag == "policy:request_stopped"))
            || (self.source == "local" && self.code == "local_session_blocked")
    }

    /// HTTP and committed SSE expose the same semantic status. Omitting status
    /// for the default-off path preserves its existing public error envelope.
    pub fn public_error(&self) -> Value {
        let mut error = json!({
            "type":"permission_error", "message":self.message,
            "code":self.code, "source":self.source, "tags":self.tags,
        });
        if !self.rule_ids.is_empty() {
            error["rule_ids"] = json!(self.rule_ids);
        }
        if self.is_non_retryable_request() {
            error["status"] = json!(StatusCode::BAD_REQUEST.as_u16());
        }
        error
    }

    pub fn local_rules(hits: &[ScreeningHit], reasoning: bool) -> Self {
        let rule_ids = hits
            .iter()
            .filter(|hit| hit.action == crate::model::request_screening::ScreeningAction::Block)
            .map(|hit| hit.rule.clone())
            .collect::<Vec<_>>();
        let code = if reasoning {
            "local_reasoning_extraction_blocked"
        } else {
            "local_screening_rule_blocked"
        };
        let mut tags = vec!["local_interception".into(), format!("local:{code}")];
        tags.extend(rule_ids.iter().map(|id| format!("local:rule:{id}")));
        let names = hits
            .iter()
            .filter(|hit| hit.action == crate::model::request_screening::ScreeningAction::Block)
            .map(|hit| hit.name.chars().take(100).collect::<String>())
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            code: code.into(),
            source: "local".into(),
            tags,
            rule_ids,
            message: format!(
                "Request blocked by local screening rule(s): {names}. Review the request content before submitting again."
            ),
        }
    }

    pub fn blocked_session() -> Self {
        Self {code:"local_session_blocked".into(),source:"local".into(),tags:vec!["local_interception".into(),"local:session_blocked".into()],rule_ids:vec![],message:"This conversation was previously blocked by the refusal protection policy. Further requests for this session will not be sent upstream; contact the service operator for review.".into()}
    }

    pub fn detail(&self) -> String {
        format!(
            "{DETAIL_PREFIX}{}",
            serde_json::to_string(self).expect("risk error serializes")
        )
    }
    pub fn from_detail(detail: &str) -> Option<Self> {
        serde_json::from_str(detail.strip_prefix(DETAIL_PREFIX)?).ok()
    }

    pub fn response(&self, status: StatusCode, request_id: &str) -> Response {
        if self.is_non_retryable_request() {
            let status = StatusCode::BAD_REQUEST;
            let body = json!({"type":"error","error":self.public_error(),"request_id":request_id});
            crate::diagnostics::capture::record(
                "client_response",
                Some(request_id),
                || json!({"kind":"error","status":status.as_u16(),"body":body}),
            );
            let mut response = (status, Json(body)).into_response();
            envelope::insert_request_id_headers(response.headers_mut(), request_id);
            envelope::insert_should_retry_header(response.headers_mut(), status);
            for (name, value) in [
                ("x-error-source", self.source.as_str()),
                ("x-error-code", self.code.as_str()),
            ] {
                if let Ok(value) = HeaderValue::from_str(value) {
                    response.headers_mut().insert(name, value);
                }
            }
            return response;
        }
        envelope::tagged_error_response_with_id(
            status,
            "permission_error",
            &self.message,
            request_id,
            self,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_risk_error_preserves_reason_tags_without_raw_account_detail() {
        let metadata:MetadataEvent=serde_json::from_value(serde_json::json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER","explanation":"The selected model cannot continue this conversation. Internal credential #123 should not be exposed."}}})).unwrap();
        let risk = RiskError::from_metadata(&metadata);
        assert_eq!(risk.source, "upstream");
        assert!(risk.tags.iter().any(|tag| tag == "upstream:cyber"));
        assert!(risk.message.contains("CYBER"));
        assert!(!risk.message.contains("credential"));
        assert_eq!(
            RiskError::from_detail(&risk.detail()).unwrap().code,
            risk.code
        );
        let session = RiskError::blocked_session();
        assert_eq!(session.source, "local");
        assert_eq!(
            session.tags,
            vec!["local_interception", "local:session_blocked"]
        );
    }

    #[tokio::test]
    async fn non_retryable_upstream_request_is_opt_in_and_keeps_reason_and_headers() {
        let metadata: MetadataEvent = serde_json::from_value(
            json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER"}}}),
        )
        .unwrap();
        for enabled in [false, true] {
            let risk = RiskError::from_metadata(&metadata)
                .with_policy_stop(true)
                .with_non_retryable_request(enabled)
                .with_non_retryable_request(enabled);
            let response = risk.response(StatusCode::FORBIDDEN, "req_non_retryable");
            assert_eq!(
                response.status(),
                if enabled {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::FORBIDDEN
                }
            );
            assert_eq!(response.headers()["x-should-retry"], "false");
            assert_eq!(response.headers()["x-error-source"], "upstream");
            assert_eq!(response.headers()["x-error-code"], "upstream_cyber");
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["error"]["type"], "permission_error");
            assert_eq!(value["error"]["code"], "upstream_cyber");
            assert_eq!(value["error"]["status"].as_u64(), enabled.then_some(400));
            assert_eq!(
                risk.tags
                    .iter()
                    .filter(|tag| *tag == "policy:non_retryable_request")
                    .count(),
                usize::from(enabled)
            );
            assert!(value.get("usage").is_none());
        }
        let ordinary = RiskError::from_metadata(&metadata).with_non_retryable_request(true);
        assert!(
            !ordinary.is_non_retryable_request(),
            "an upstream error without policy stop is unchanged"
        );
        for enabled in [false, true] {
            let local = RiskError::blocked_session()
                .with_non_retryable_request(enabled)
                .with_non_retryable_request(enabled);
            assert_eq!(local.is_non_retryable_request(), enabled);
            let response = local.response(StatusCode::FORBIDDEN, "req_local");
            assert_eq!(
                response.status(),
                if enabled {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::FORBIDDEN
                }
            );
            assert_eq!(response.headers()["x-should-retry"], "false");
            assert_eq!(response.headers()["x-error-source"], "local");
            assert_eq!(response.headers()["x-error-code"], "local_session_blocked");
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["error"]["status"].as_u64(), enabled.then_some(400));
            assert!(value.get("usage").is_none());
            assert_eq!(
                local
                    .tags
                    .iter()
                    .filter(|tag| *tag == "policy:non_retryable_request")
                    .count(),
                usize::from(enabled)
            );
        }
        let local = RiskError::local_rules(&[], false)
            .with_policy_stop(true)
            .with_non_retryable_request(true);
        assert!(!local.is_non_retryable_request());
        assert_eq!(
            local.response(StatusCode::FORBIDDEN, "req_local").status(),
            StatusCode::FORBIDDEN
        );
        let reasoning = RiskError::local_rules(&[], true).with_non_retryable_request(true);
        assert!(!reasoning.is_non_retryable_request());
    }

    #[tokio::test]
    async fn initial_local_interception_has_an_independent_opt_in_request_contract() {
        for reasoning in [false, true] {
            for enabled in [false, true] {
                let risk = RiskError::local_rules(&[], reasoning)
                    .with_non_retryable_local_interception(enabled)
                    .with_non_retryable_local_interception(enabled);
                let response = risk.response(StatusCode::FORBIDDEN, "req_local_rule");
                assert_eq!(
                    response.status(),
                    if enabled {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::FORBIDDEN
                    }
                );
                assert_eq!(response.headers()["x-should-retry"], "false");
                assert_eq!(response.headers()["x-error-source"], "local");
                assert_eq!(response.headers()["x-error-code"], risk.code);
                assert_eq!(
                    risk.tags
                        .iter()
                        .filter(|tag| *tag == "policy:non_retryable_request")
                        .count(),
                    usize::from(enabled)
                );
                let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                    .await
                    .unwrap();
                let value: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["error"]["source"], "local");
                assert_eq!(value["error"]["code"], risk.code);
                assert_eq!(value["error"]["status"].as_u64(), enabled.then_some(400));
                assert!(value.get("usage").is_none());
            }
        }
        let metadata: MetadataEvent =
            serde_json::from_value(json!({"stopReason":"CONTENT_FILTERED"})).unwrap();
        assert!(
            !RiskError::from_metadata(&metadata)
                .with_policy_stop(true)
                .with_non_retryable_local_interception(true)
                .is_non_retryable_request()
        );
        assert!(
            !RiskError::blocked_session()
                .with_non_retryable_local_interception(true)
                .is_non_retryable_request()
        );
        let default = crate::model::request_screening::SessionProtectionConfig::default();
        assert!(!default.non_retryable_local_interception);
        assert!(
            serde_json::to_value(default)
                .unwrap()
                .get("nonRetryableLocalInterception")
                .is_none()
        );
    }
}
