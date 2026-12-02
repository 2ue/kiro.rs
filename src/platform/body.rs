use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::payload::PayloadGuardReport;
use crate::config::PayloadGuardConfig;

pub(crate) struct PayloadGuardRetry {
    pub(crate) body: Bytes,
    pub(crate) report: PayloadGuardReport,
}

pub(crate) trait PlatformBodyFeatures: Send + Sync {
    fn payload_guard_retry(
        &self,
        body: &Bytes,
        config: PayloadGuardConfig,
    ) -> Option<PayloadGuardRetry>;
    fn sanitize_response_content(&self, value: &mut Value, known_tool_names: Vec<String>) -> bool;
    fn protocol_contamination_detail(&self) -> &'static str;
}
