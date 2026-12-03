use bytes::Bytes;
use serde_json::Value;

#[cfg(test)]
use crate::common::contracts::response::SseModelRewrite;

pub trait ResponseModelRewriter: Send + Sync {
    fn event_may_declare_model(&self, event: &[u8]) -> bool;
    fn rewrite_value(
        &self,
        value: &mut Value,
        client_model: Option<&str>,
    ) -> Option<(Option<String>, bool)>;
    #[cfg(test)]
    fn rewrite_event(&self, event: &[u8], client_model: Option<&str>) -> SseModelRewrite;
    fn rewrite_body(&self, body: Bytes, client_model: &str) -> Bytes;
    fn declared_model(&self, value: &Value) -> Option<String>;
}

pub trait EarlyCommitProtocol: Send + Sync {
    fn is_start_value(
        &self,
        explicit_event_name: Option<&str>,
        first_data_value: Option<&Value>,
    ) -> bool;
    fn start_usage_value<'a>(&self, first_data_value: &'a Value) -> Option<&'a Value>;
    fn zero_start_usage_value(&self, value: &mut Value) -> bool;
    fn backfill_final_usage_value(&self, value: &mut Value, start_usage: &Value) -> bool;
    #[cfg(test)]
    fn is_start_event(&self, event: &[u8]) -> bool;
    #[cfg(test)]
    fn start_usage(&self, event: &[u8]) -> Option<Value>;
    #[cfg(test)]
    fn zero_start_usage(&self, event: &[u8]) -> Vec<u8>;
    #[cfg(test)]
    fn backfill_final_usage(&self, event: &[u8], start_usage: &Value) -> Option<Vec<u8>>;
    fn is_keepalive_event_name(&self, explicit_event_name: Option<&str>) -> bool;
    fn keepalive_event(&self) -> &'static [u8];
    fn supported(&self) -> bool;
}
