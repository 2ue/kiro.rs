//! Stable, public refusal reasons. No credential identifiers or raw error bodies.
use super::{envelope, request_screening::ScreeningHit};
use crate::kiro::model::events::MetadataEvent;
use axum::{http::StatusCode, response::Response};
use serde::{Deserialize, Serialize};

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
}
