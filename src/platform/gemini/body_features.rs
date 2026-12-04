use bytes::Bytes;
use serde_json::Value;

use crate::config::PayloadGuardConfig;
use crate::platform::body::{PayloadGuardRetry, PlatformBodyFeatures};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiBodyFeatures;
pub(crate) static GEMINI_BODY_FEATURES: GeminiBodyFeatures = GeminiBodyFeatures;

impl PlatformBodyFeatures for GeminiBodyFeatures {
    fn payload_guard_retry(
        &self,
        _body: &Bytes,
        _config: PayloadGuardConfig,
    ) -> Option<PayloadGuardRetry> {
        None
    }
    fn sanitize_response_content(
        &self,
        _value: &mut Value,
        _known_tool_names: Vec<String>,
    ) -> bool {
        false
    }
    fn protocol_contamination_detail(&self) -> &'static str {
        "protocol response content was not modified"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_body_features_do_not_trim_requests_or_sanitize_gemini_parts() {
        let body = Bytes::from_static(b"{ \"contents\": [] }");
        let guard = PayloadGuardConfig {
            enabled: true,
            max_bytes: 1,
            trim_history: true,
            shaping: crate::config::PayloadShapingConfig::default(),
        };
        assert!(
            GEMINI_BODY_FEATURES
                .payload_guard_retry(&body, guard)
                .is_none()
        );
        let mut response = serde_json::json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"unknown","args":{"opaque":true}}},{"text":"<thinking>verbatim</thinking>"}]}}]});
        let original = response.clone();
        assert!(
            !GEMINI_BODY_FEATURES.sanitize_response_content(&mut response, vec!["known".into()],)
        );
        assert_eq!(response, original);
    }
}
