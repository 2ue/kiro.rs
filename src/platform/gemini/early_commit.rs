use crate::platform::response::EarlyCommitProtocol;
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiEarlyCommitProtocol;
pub(crate) static GEMINI_EARLY_COMMIT_PROTOCOL: GeminiEarlyCommitProtocol =
    GeminiEarlyCommitProtocol;

impl EarlyCommitProtocol for GeminiEarlyCommitProtocol {
    fn is_start_value(
        &self,
        _explicit_event_name: Option<&str>,
        _first_data_value: Option<&Value>,
    ) -> bool {
        false
    }
    fn start_usage_value<'a>(&self, _first_data_value: &'a Value) -> Option<&'a Value> {
        None
    }
    fn zero_start_usage_value(&self, _value: &mut Value) -> bool {
        false
    }
    fn backfill_final_usage_value(&self, _value: &mut Value, _start_usage: &Value) -> bool {
        false
    }
    #[cfg(test)]
    fn is_start_event(&self, _event: &[u8]) -> bool {
        false
    }
    #[cfg(test)]
    fn start_usage(&self, _event: &[u8]) -> Option<Value> {
        None
    }
    #[cfg(test)]
    fn zero_start_usage(&self, event: &[u8]) -> Vec<u8> {
        event.to_vec()
    }
    #[cfg(test)]
    fn backfill_final_usage(&self, _event: &[u8], _start_usage: &Value) -> Option<Vec<u8>> {
        None
    }
    fn is_keepalive_event_name(&self, _explicit_event_name: Option<&str>) -> bool {
        false
    }
    fn keepalive_event(&self) -> &'static [u8] {
        b": keepalive\n\n"
    }
    fn supported(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gemini_never_early_commits_or_changes_start_usage() {
        let mut value = serde_json::json!({"usageMetadata":{"promptTokenCount":7}});
        let original = value.clone();
        assert!(!GEMINI_EARLY_COMMIT_PROTOCOL.supported());
        assert!(!GEMINI_EARLY_COMMIT_PROTOCOL.is_start_value(Some("message_start"), Some(&value)));
        assert!(
            GEMINI_EARLY_COMMIT_PROTOCOL
                .start_usage_value(&value)
                .is_none()
        );
        assert!(!GEMINI_EARLY_COMMIT_PROTOCOL.zero_start_usage_value(&mut value));
        assert!(!GEMINI_EARLY_COMMIT_PROTOCOL.backfill_final_usage_value(&mut value, &original));
        assert_eq!(value, original);
        assert_eq!(
            GEMINI_EARLY_COMMIT_PROTOCOL.keepalive_event(),
            b": keepalive\n\n"
        );
    }
}
