use bytes::Bytes;
use serde_json::Value;

use crate::config::PayloadGuardConfig;
use crate::platform::body::{PayloadGuardRetry, PlatformBodyFeatures};

use super::features::body_patch::BodyPatchSet;
use super::features::history_sanitize::{
    RESPONSE_PROTOCOL_CONTAMINATION_DETAIL, sanitize_response_content,
};
use super::features::payload_guard::{route_trim_report, trim_route_messages};

impl PlatformBodyFeatures for super::ClaudeAdapter {
    fn payload_guard_retry(
        &self,
        body: &Bytes,
        config: PayloadGuardConfig,
    ) -> Option<PayloadGuardRetry> {
        let original: Value = serde_json::from_slice(body).ok()?;
        let messages = trim_route_messages(&original, config)?;
        let mut patches = BodyPatchSet::default();
        patches.set("/messages", messages, "payload_guard");
        let body = patches.apply(body);
        let after = serde_json::from_slice(&body).ok()?;
        Some(PayloadGuardRetry {
            body,
            report: route_trim_report(&original, &after, config),
        })
    }

    fn sanitize_response_content(&self, value: &mut Value, known_tool_names: Vec<String>) -> bool {
        sanitize_response_content(value, known_tool_names).blocks > 0
    }

    fn protocol_contamination_detail(&self) -> &'static str {
        RESPONSE_PROTOCOL_CONTAMINATION_DETAIL
    }
}
