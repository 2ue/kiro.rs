use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::debug::{
    ExternalUsageDebugUsageCandidate, ExternalWireDebugSseSemanticSummary,
};

pub trait DebugSummarizer: Send + Sync {
    fn request_summary(&self, body: &Bytes) -> Value;
    fn response_summary(&self, value: &Value) -> Value;
    fn response_bytes_summary(&self, body: &[u8]) -> Value;
    fn usage_candidates(&self, value: &Value) -> Vec<ExternalUsageDebugUsageCandidate>;
    fn record_sse_value(
        &self,
        summary: &mut ExternalWireDebugSseSemanticSummary,
        event_index: u64,
        value: &Value,
    );
}
