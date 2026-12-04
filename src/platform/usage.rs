use serde_json::Value;

use crate::common::contracts::upstream_usage::{
    NormalizedUsageValue, UsagePatch, UsageSlot, UsageSlots,
};
use crate::common::contracts::usage::CacheUsage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamUsageCommitPolicy {
    Stateless,
    OnceAfterTerminal,
}

pub trait UsageCodec: Send + Sync {
    fn stream_usage_commit_policy(&self) -> StreamUsageCommitPolicy {
        StreamUsageCommitPolicy::Stateless
    }
    fn event_may_have_usage(&self, event: &[u8]) -> bool;
    fn read_usage_value(&self, value: &Value) -> Option<CacheUsage>;
    fn read_reported_usage(&self, value: &Value) -> Option<CacheUsage>;
    fn projection_input(&self, value: &Value) -> (Option<CacheUsage>, i32, bool);
    fn write_usage_value(&self, value: &mut Value, usage: CacheUsage) -> Option<()>;
    fn repair_usage_fields(&self, value: &mut Value, input: Option<i32>, output: Option<i32>);
    fn repair_slot_mut<'a>(&self, value: &'a mut Value) -> Option<&'a mut Value>;
    fn select_non_stream_candidate(&self, value: &Value) -> Option<(&'static str, &'static str)>;
    fn body_usage_mut<'a>(&self, value: &'a mut Value) -> Option<&'a mut Value>;
    fn write_body_usage(
        &self,
        value: &mut Value,
        usage: CacheUsage,
        include_cache_creation_breakdown: bool,
    ) -> bool;
    fn write_candidate_body_usage(
        &self,
        value: &mut Value,
        source_pointer: &str,
        usage: CacheUsage,
        include_cache_creation_breakdown: bool,
    ) -> bool;
    fn is_non_stream_response(&self, value: &Value) -> bool;
    fn estimate_non_stream_output(&self, value: &Value) -> Option<i32>;
    fn estimate_fallback_output(&self, value: &Value) -> Option<i32>;
    fn read_slots(&self, value: &Value) -> UsageSlots;
    fn slot_value_mut<'a>(&self, value: &'a mut Value, slot: UsageSlot) -> Option<&'a mut Value>;

    fn read_raw_patch(&self, value: &Value) -> UsagePatch;
    fn read_raw_response_patch(&self, value: &Value) -> UsagePatch;
    fn raw_response_usage<'a>(&self, _value: &'a Value) -> Option<&'a Value> {
        None
    }
    fn normalize(&self, value: &mut Value) -> NormalizedUsageValue;
    fn merge(&self, existing: Option<CacheUsage>, incoming: CacheUsage) -> CacheUsage;
}
