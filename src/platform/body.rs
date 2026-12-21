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

/// 剥掉请求体里所有 `cache_control` 标记，返回是否有改动。
pub(crate) fn strip_cache_control_markers(value: &mut Value) -> bool {
    match value {
        Value::Object(map) => {
            let mut removed = map.remove("cache_control").is_some();
            for nested in map.values_mut() {
                removed |= strip_cache_control_markers(nested);
            }
            removed
        }
        Value::Array(items) => {
            let mut removed = false;
            for item in items {
                removed |= strip_cache_control_markers(item);
            }
            removed
        }
        _ => false,
    }
}
