use serde_json::json;

use crate::common::contracts::usage::CacheUsage;

pub(crate) fn write_projected_usage(
    usage: &mut serde_json::Value,
    projected: CacheUsage,
) -> Option<()> {
    let projected_json = projected.to_anthropic_usage_json();
    let obj = usage.as_object_mut()?;
    let projected_obj = projected_json.as_object()?;
    for (key, value) in projected_obj {
        obj.insert(key.clone(), value.clone());
    }
    obj.remove("cache_creation_5m_input_tokens");
    obj.remove("cache_creation_1h_input_tokens");
    apply_projected_cache_creation_breakdown(obj, projected);
    Some(())
}

pub(crate) fn apply_projected_cache_creation_breakdown(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    usage: CacheUsage,
) {
    match usage.cache_creation_breakdown_json() {
        Some(breakdown) => {
            obj.insert("cache_creation".to_string(), breakdown);
        }
        None => {
            obj.remove("cache_creation");
        }
    }
}

impl CacheUsage {
    pub fn to_anthropic_usage_json(self) -> serde_json::Value {
        self.to_anthropic_usage_json_with_thinking_tokens(None)
    }

    pub fn to_anthropic_usage_json_with_thinking_tokens(
        self,
        thinking_tokens: Option<i32>,
    ) -> serde_json::Value {
        let mut usage = json!({
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "cache_creation_input_tokens": self.cache_creation_input_tokens,
            "cache_read_input_tokens": self.cache_read_input_tokens,
            // Anthropic's MessageDeltaUsage schema keeps these optional payloads
            // present as null when the request did not use thinking or server tools.
            "output_tokens_details": null,
            "server_tool_use": null
        });
        if let Some(breakdown) = self.cache_creation_breakdown_json() {
            usage["cache_creation"] = breakdown;
        }

        if let Some(thinking_tokens) = thinking_tokens.filter(|tokens| *tokens > 0) {
            usage["output_tokens_details"] = json!({
                "thinking_tokens": thinking_tokens,
            });
        }

        usage
    }

    /// The standard `cache_creation` object (`ephemeral_5m_input_tokens` /
    /// `ephemeral_1h_input_tokens`), present only when there is a cache write. The two fields
    /// always add up to `cache_creation_input_tokens`; any unassigned remainder counts as 5m.
    pub fn cache_creation_breakdown_json(self) -> Option<serde_json::Value> {
        let creation = self.cache_creation_input_tokens.max(0);
        if creation == 0 {
            return None;
        }
        let one_hour = self.cache_creation_1h_input_tokens.max(0).min(creation);
        Some(json!({
            "ephemeral_5m_input_tokens": creation - one_hour,
            "ephemeral_1h_input_tokens": one_hour,
        }))
    }
}

use serde_json::Value;

use crate::common::contracts::upstream_usage::{
    CommitKind, NormalizedUsageValue, ObservedUpstreamUsage, UsagePatch, UsageSlot, UsageSlotValue,
    UsageSlots,
};
use crate::platform::usage::UsageCodec;

fn tokens(value: &Value, key: &str) -> Option<i32> {
    value
        .get(key)?
        .as_u64()
        .map(|n| n.min(i32::MAX as u64) as i32)
}

pub(crate) fn read_usage_patch(value: &serde_json::Value) -> UsagePatch {
    let input = tokens(value, "input_tokens").or_else(|| tokens(value, "prompt_tokens"));
    let output = tokens(value, "output_tokens").or_else(|| tokens(value, "completion_tokens"));
    let read = tokens(value, "cache_read_input_tokens");
    let total = tokens(value, "cache_creation_input_tokens");
    let breakdown = &value["cache_creation"];
    let short = tokens(breakdown, "ephemeral_5m_input_tokens")
        .or_else(|| tokens(value, "cache_creation_5m_input_tokens"));
    let long = tokens(breakdown, "ephemeral_1h_input_tokens")
        .or_else(|| tokens(value, "cache_creation_1h_input_tokens"));
    UsagePatch {
        input,
        output,
        read,
        total,
        short,
        long,
    }
}

impl ObservedUpstreamUsage {
    pub(crate) fn observe(&mut self, value: &serde_json::Value) {
        self.apply_patch(CLAUDE_USAGE_CODEC.read_raw_patch(value));
    }

    pub(crate) fn observe_response(&mut self, value: &Value) {
        for path in [
            "/usage",
            "/message/usage",
            "/delta/usage",
            "/data/usage",
            "/response/usage",
        ] {
            if let Some(usage) = value.pointer(path) {
                let mut candidate = Self::default();
                candidate.observe(usage);
                if candidate.usage.is_some() {
                    self.observe(usage);
                    return;
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn observe_sse(&mut self, event: &[u8]) {
        if !event.windows(7).any(|part| part == b"\"usage\"") {
            return;
        }
        let Ok(text) = std::str::from_utf8(event) else {
            return;
        };
        let data = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(value) = serde_json::from_str::<Value>(&data) {
            self.observe_response(&value);
        }
    }
}

pub(crate) fn select_non_stream_usage_candidate(
    value: &serde_json::Value,
) -> Option<(&'static str, &'static str)> {
    const CANDIDATES: [(&str, &str); 5] = [
        ("$.usage", "/usage"),
        ("$.message.usage", "/message/usage"),
        ("$.delta.usage", "/delta/usage"),
        ("$.data.usage", "/data/usage"),
        ("$.response.usage", "/response/usage"),
    ];
    CANDIDATES.into_iter().find(|(_, pointer)| {
        value
            .pointer(pointer)
            .and_then(cache_usage_from_any_value)
            .is_some()
    })
}

pub(crate) fn normalize_external_usage_value(
    usage: &mut serde_json::Value,
) -> NormalizedUsageValue {
    if let Some(usage) = cache_usage_from_value(usage) {
        return NormalizedUsageValue {
            usage: Some(usage),
            changed: false,
        };
    }

    let Some(openai_usage) = openai_usage_from_value(usage) else {
        return NormalizedUsageValue {
            usage: None,
            changed: false,
        };
    };
    let Some(obj) = usage.as_object_mut() else {
        return NormalizedUsageValue {
            usage: Some(openai_usage),
            changed: false,
        };
    };
    obj.insert("input_tokens".to_string(), json!(openai_usage.input_tokens));
    obj.insert(
        "output_tokens".to_string(),
        json!(openai_usage.output_tokens),
    );
    obj.entry("cache_creation_input_tokens".to_string())
        .or_insert_with(|| json!(0));
    obj.entry("cache_read_input_tokens".to_string())
        .or_insert_with(|| json!(0));
    NormalizedUsageValue {
        usage: Some(openai_usage),
        changed: true,
    }
}

pub(crate) fn cache_usage_from_any_value(value: &serde_json::Value) -> Option<CacheUsage> {
    cache_usage_from_value(value).or_else(|| openai_usage_from_value(value))
}

pub(crate) fn openai_usage_from_value(value: &serde_json::Value) -> Option<CacheUsage> {
    let input_tokens = usage_i32(value, "prompt_tokens");
    let output_tokens = usage_i32(value, "completion_tokens");
    if input_tokens == 0 && output_tokens == 0 {
        return None;
    }
    Some(CacheUsage {
        total_input_tokens: input_tokens,
        input_tokens,
        output_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    })
}

pub(crate) fn set_top_level_usage_value(
    value: &mut serde_json::Value,
    usage: serde_json::Value,
) -> bool {
    let Some(obj) = value.as_object_mut() else {
        return false;
    };
    if obj.get("usage") == Some(&usage) {
        return false;
    }
    obj.insert("usage".to_string(), usage);
    true
}

pub(crate) fn anthropic_usage_value_for_body(
    usage: CacheUsage,
    include_cache_creation_breakdown: bool,
) -> serde_json::Value {
    let mut value = usage.to_anthropic_usage_json();
    if let Some(obj) = value
        .as_object_mut()
        .filter(|_| include_cache_creation_breakdown)
    {
        apply_projected_cache_creation_breakdown(obj, usage);
    }
    value
}

pub(crate) fn normal_non_stream_model_response(value: &serde_json::Value) -> bool {
    value
        .get("type")
        .and_then(|value| value.as_str())
        .is_some_and(|value| value == "message")
        || value.get("content").is_some()
        || value.pointer("/message/content").is_some()
        || value.pointer("/data/content").is_some()
        || value.pointer("/response/content").is_some()
}

pub(crate) fn estimate_unrecognized_non_stream_output_tokens(
    value: &serde_json::Value,
) -> Option<i32> {
    estimate_openai_choices_output_tokens(value).or_else(|| {
        const STRING_POINTERS: [&str; 7] = [
            "/output_text",
            "/text",
            "/result",
            "/data/output_text",
            "/data/text",
            "/data/result",
            "/response/output_text",
        ];
        STRING_POINTERS
            .iter()
            .find_map(|pointer| string_output_tokens(value.pointer(pointer)))
    })
}

pub(crate) fn estimate_openai_choices_output_tokens(value: &serde_json::Value) -> Option<i32> {
    let choices = value.get("choices")?.as_array()?;
    let mut tokens = 0i32;
    let mut observed = false;
    for choice in choices {
        for pointer in ["/message/content", "/delta/content", "/text"] {
            let Some(candidate) = choice.pointer(pointer) else {
                continue;
            };
            if let Some(candidate_tokens) = estimate_json_output_fragment_tokens(candidate) {
                tokens = tokens.saturating_add(candidate_tokens);
                observed = true;
            }
        }
    }
    Some(if observed { tokens.max(1) } else { 0 })
}

pub(crate) fn estimate_json_output_fragment_tokens(value: &serde_json::Value) -> Option<i32> {
    match value {
        serde_json::Value::String(text) => (!text.trim().is_empty())
            .then(|| (crate::common::tokens::count_tokens(text) as i32).max(1)),
        serde_json::Value::Array(items) if content_items_have_external_output(items) => {
            Some(super::tokens::estimate_output_tokens(items).max(0))
        }
        serde_json::Value::Array(_) => Some(0),
        _ => None,
    }
}

pub(crate) fn string_output_tokens(value: Option<&serde_json::Value>) -> Option<i32> {
    let text = value?.as_str()?;
    (!text.trim().is_empty()).then(|| (crate::common::tokens::count_tokens(text) as i32).max(1))
}

pub(crate) fn estimate_non_stream_output_tokens(value: &serde_json::Value) -> Option<i32> {
    const CONTENT_POINTERS: [&str; 4] = [
        "/content",
        "/message/content",
        "/data/content",
        "/response/content",
    ];
    for pointer in CONTENT_POINTERS {
        let Some(content) = value.pointer(pointer) else {
            continue;
        };
        match content {
            serde_json::Value::Array(items) if content_items_have_external_output(items) => {
                return Some(super::tokens::estimate_output_tokens(items).max(0));
            }
            serde_json::Value::Array(_) => {
                return Some(0);
            }
            serde_json::Value::String(text) => {
                let output_tokens = if text.trim().is_empty() {
                    0
                } else {
                    (crate::common::tokens::count_tokens(text) as i32).max(1)
                };
                return Some(output_tokens);
            }
            _ => {}
        }
    }
    if non_stream_response_has_stop_reason(value) {
        return Some(0);
    }
    None
}

fn content_items_have_external_output(items: &[serde_json::Value]) -> bool {
    items.iter().any(|item| {
        item.get("text")
            .and_then(|value| value.as_str())
            .is_some_and(|text| !text.trim().is_empty())
            || item
                .get("thinking")
                .and_then(|value| value.as_str())
                .is_some_and(|text| !text.trim().is_empty())
            || item
                .get("type")
                .and_then(|value| value.as_str())
                .is_some_and(|value| value == "tool_use")
    })
}

fn non_stream_response_has_stop_reason(value: &serde_json::Value) -> bool {
    value.get("stop_reason").is_some()
        || value.pointer("/message/stop_reason").is_some()
        || value.pointer("/data/stop_reason").is_some()
        || value.pointer("/response/stop_reason").is_some()
}

pub(crate) fn merge_external_usage(
    existing: Option<CacheUsage>,
    incoming: CacheUsage,
) -> CacheUsage {
    let Some(existing) = existing else {
        return incoming;
    };
    let input_tokens = existing.input_tokens.max(incoming.input_tokens);
    let output_tokens = existing.output_tokens.max(incoming.output_tokens);
    let cache_read_input_tokens = existing
        .cache_read_input_tokens
        .max(incoming.cache_read_input_tokens);
    let cache_creation_input_tokens = existing
        .cache_creation_input_tokens
        .max(incoming.cache_creation_input_tokens);
    let cache_creation_5m_input_tokens = existing
        .cache_creation_5m_input_tokens
        .max(incoming.cache_creation_5m_input_tokens)
        .min(cache_creation_input_tokens);
    let cache_creation_1h_input_tokens = existing
        .cache_creation_1h_input_tokens
        .max(incoming.cache_creation_1h_input_tokens)
        .min(cache_creation_input_tokens.saturating_sub(cache_creation_5m_input_tokens));
    CacheUsage {
        total_input_tokens: input_tokens
            .saturating_add(cache_read_input_tokens)
            .saturating_add(cache_creation_input_tokens),
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens,
    }
}

pub(crate) fn cache_usage_from_value(value: &serde_json::Value) -> Option<CacheUsage> {
    let input_tokens = usage_i32(value, "input_tokens");
    let output_tokens = usage_i32(value, "output_tokens");
    let mut cache_creation_input_tokens = usage_i32(value, "cache_creation_input_tokens");
    let cache_read_input_tokens = usage_i32(value, "cache_read_input_tokens");
    let nested_cache_creation = value.get("cache_creation");
    let nested_cache_creation_5m_input_tokens = nested_cache_creation
        .map(|value| usage_i32(value, "ephemeral_5m_input_tokens"))
        .unwrap_or(0);
    let nested_cache_creation_1h_input_tokens = nested_cache_creation
        .map(|value| usage_i32(value, "ephemeral_1h_input_tokens"))
        .unwrap_or(0);
    let mut cache_creation_5m_input_tokens = usage_i32(value, "cache_creation_5m_input_tokens")
        .max(nested_cache_creation_5m_input_tokens);
    let mut cache_creation_1h_input_tokens = usage_i32(value, "cache_creation_1h_input_tokens")
        .max(nested_cache_creation_1h_input_tokens);
    let nested_cache_creation_input_tokens =
        cache_creation_5m_input_tokens.saturating_add(cache_creation_1h_input_tokens);
    cache_creation_input_tokens =
        cache_creation_input_tokens.max(nested_cache_creation_input_tokens);
    cache_creation_5m_input_tokens =
        cache_creation_5m_input_tokens.min(cache_creation_input_tokens);
    cache_creation_1h_input_tokens = cache_creation_1h_input_tokens
        .min(cache_creation_input_tokens.saturating_sub(cache_creation_5m_input_tokens));
    if input_tokens == 0
        && output_tokens == 0
        && cache_creation_input_tokens == 0
        && cache_read_input_tokens == 0
    {
        return None;
    }
    Some(CacheUsage {
        total_input_tokens: input_tokens
            .saturating_add(cache_creation_input_tokens)
            .saturating_add(cache_read_input_tokens),
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens,
    })
}

pub(crate) fn usage_i32(value: &serde_json::Value, key: &str) -> i32 {
    value
        .get(key)
        .and_then(|value| value.as_i64())
        .unwrap_or(0)
        .clamp(0, i32::MAX as i64) as i32
}

fn usage_slot_pointer(slot: UsageSlot) -> &'static str {
    match slot {
        UsageSlot::TopLevel => "/usage",
        UsageSlot::Message => "/message/usage",
        UsageSlot::Delta => "/delta/usage",
    }
}

pub(crate) fn read_usage_slots(value: &Value) -> UsageSlots {
    let mut values = Vec::new();
    let mut handled_top_level = false;
    if let Some(usage) = value.get("usage") {
        handled_top_level = true;
        values.push(UsageSlotValue {
            slot: UsageSlot::TopLevel,
            commit: CommitKind::Commit,
            usage: cache_usage_from_any_value(usage),
        });
    }
    if let Some(usage) = value
        .get("message")
        .and_then(|message| message.get("usage"))
    {
        values.push(UsageSlotValue {
            slot: UsageSlot::Message,
            commit: CommitKind::Observe,
            usage: cache_usage_from_any_value(usage),
        });
    }
    if !handled_top_level
        && let Some(usage) = value.get("delta").and_then(|delta| delta.get("usage"))
    {
        values.push(UsageSlotValue {
            slot: UsageSlot::Delta,
            commit: CommitKind::Commit,
            usage: cache_usage_from_any_value(usage),
        });
    }
    UsageSlots { values }
}

#[derive(Debug)]
pub(crate) struct ClaudeUsageCodec;

pub(crate) static CLAUDE_USAGE_CODEC: ClaudeUsageCodec = ClaudeUsageCodec;

impl UsageCodec for ClaudeUsageCodec {
    fn event_may_have_usage(&self, event: &[u8]) -> bool {
        event.windows(7).any(|part| part == b"\"usage\"")
    }

    fn read_usage_value(&self, value: &Value) -> Option<CacheUsage> {
        cache_usage_from_any_value(value)
    }

    fn read_reported_usage(&self, value: &Value) -> Option<CacheUsage> {
        cache_usage_from_value(value)
    }

    fn projection_input(&self, value: &Value) -> (Option<CacheUsage>, i32, bool) {
        (
            cache_usage_from_any_value(value),
            usage_i32(value, "output_tokens"),
            usage_i32(value, "cache_read_input_tokens") > 0,
        )
    }

    fn write_usage_value(&self, value: &mut Value, usage: CacheUsage) -> Option<()> {
        write_projected_usage(value, usage)
    }

    fn repair_usage_fields(&self, value: &mut Value, input: Option<i32>, output: Option<i32>) {
        let Some(object) = value.as_object_mut() else {
            return;
        };
        for (anthropic_key, openai_key, tokens) in [
            ("input_tokens", "prompt_tokens", input),
            ("output_tokens", "completion_tokens", output),
        ] {
            if let Some(tokens) = tokens {
                object.insert(anthropic_key.to_string(), Value::from(tokens));
                if object.contains_key(openai_key) {
                    object.insert(openai_key.to_string(), Value::from(tokens));
                }
            }
        }
    }

    fn repair_slot_mut<'a>(&self, value: &'a mut Value) -> Option<&'a mut Value> {
        if value.get("usage").is_some_and(Value::is_object) {
            value.get_mut("usage")
        } else {
            value.get_mut("delta")?.get_mut("usage")
        }
    }

    fn select_non_stream_candidate(&self, value: &Value) -> Option<(&'static str, &'static str)> {
        select_non_stream_usage_candidate(value)
    }

    fn write_body_usage(
        &self,
        value: &mut Value,
        usage: CacheUsage,
        include_cache_creation_breakdown: bool,
    ) -> bool {
        set_top_level_usage_value(
            value,
            anthropic_usage_value_for_body(usage, include_cache_creation_breakdown),
        )
    }

    fn is_non_stream_response(&self, value: &Value) -> bool {
        normal_non_stream_model_response(value)
    }

    fn estimate_non_stream_output(&self, value: &Value) -> Option<i32> {
        estimate_non_stream_output_tokens(value)
    }

    fn estimate_fallback_output(&self, value: &Value) -> Option<i32> {
        estimate_unrecognized_non_stream_output_tokens(value)
    }

    fn read_slots(&self, value: &Value) -> UsageSlots {
        read_usage_slots(value)
    }

    fn slot_value_mut<'a>(&self, value: &'a mut Value, slot: UsageSlot) -> Option<&'a mut Value> {
        value.pointer_mut(usage_slot_pointer(slot))
    }

    fn read_raw_patch(&self, value: &Value) -> UsagePatch {
        read_usage_patch(value)
    }

    fn observe_raw(&self, observed: &mut ObservedUpstreamUsage, value: &Value) {
        observed.observe_response(value);
    }

    fn normalize(&self, value: &mut Value) -> NormalizedUsageValue {
        normalize_external_usage_value(value)
    }

    fn merge(&self, existing: Option<CacheUsage>, incoming: CacheUsage) -> CacheUsage {
        merge_external_usage(existing, incoming)
    }
}

#[cfg(test)]
mod codec_tests {
    use super::*;

    #[test]
    fn sse_usage_slots_preserve_existence_order_and_commit_roles() {
        let value = json!({
            "usage": null,
            "message": {"usage": {"input_tokens": 7}},
            "delta": {"usage": {"input_tokens": 11}},
        });
        let slots = CLAUDE_USAGE_CODEC.read_slots(&value);
        assert_eq!(slots.values.len(), 2);
        assert_eq!(slots.values[0].slot, UsageSlot::TopLevel);
        assert_eq!(slots.values[0].commit, CommitKind::Commit);
        assert_eq!(slots.values[0].usage, None);
        assert_eq!(slots.values[1].slot, UsageSlot::Message);
        assert_eq!(slots.values[1].commit, CommitKind::Observe);
        assert_eq!(slots.values[1].usage.unwrap().input_tokens, 7);

        let value = json!({
            "message": {"usage": []},
            "delta": {"usage": {"input_tokens": 11}},
        });
        let slots = CLAUDE_USAGE_CODEC.read_slots(&value);
        assert_eq!(slots.values.len(), 2);
        assert_eq!(slots.values[0].slot, UsageSlot::Message);
        assert_eq!(slots.values[0].usage, None);
        assert_eq!(slots.values[1].slot, UsageSlot::Delta);
        assert_eq!(slots.values[1].commit, CommitKind::Commit);
        assert_eq!(slots.values[1].usage.unwrap().input_tokens, 11);
    }

    #[test]
    fn observed_patch_distinguishes_explicit_zero_from_absent_and_invalid_fields() {
        let mut observed = ObservedUpstreamUsage::default();
        observed.apply_patch(CLAUDE_USAGE_CODEC.read_raw_patch(&json!({
            "input_tokens": 10,
            "output_tokens": 4,
            "cache_creation_input_tokens": 9,
            "cache_creation": {"ephemeral_5m_input_tokens": 3, "ephemeral_1h_input_tokens": 6},
        })));
        observed.apply_patch(CLAUDE_USAGE_CODEC.read_raw_patch(&json!({
            "input_tokens": 0,
            "output_tokens": null,
            "cache_read_input_tokens": -1,
            "cache_creation_input_tokens": 2,
        })));
        let usage = observed.snapshot().unwrap();
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(usage.output_tokens, 4);
        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.cache_creation_input_tokens, 2);
        assert_eq!(usage.cache_creation_5m_input_tokens, 0);
        assert_eq!(usage.cache_creation_1h_input_tokens, 0);
        assert_eq!(usage.total_input_tokens, 2);
    }
}
