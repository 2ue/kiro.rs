use serde_json::{Map, Value};

use crate::common::contracts::upstream_usage::{
    CommitKind, NormalizedUsageValue, UsagePatch, UsageSlot, UsageSlotValue, UsageSlots,
};
use crate::common::contracts::usage::CacheUsage;
use crate::platform::usage::UsageCodec;

const PROMPT: &str = "promptTokenCount";
const CACHED: &str = "cachedContentTokenCount";
const TOOL: &str = "toolUsePromptTokenCount";
const OUTPUT: &str = "candidatesTokenCount";
const THOUGHT: &str = "thoughtsTokenCount";
const TOTAL: &str = "totalTokenCount";
const SLOT: &str = "usageMetadata";
const COUNTS: [&str; 6] = [PROMPT, CACHED, TOOL, OUTPUT, THOUGHT, TOTAL];
const DETAILS: [(&str, &str); 4] = [
    ("promptTokensDetails", PROMPT),
    ("cacheTokensDetails", CACHED),
    ("candidatesTokensDetails", OUTPUT),
    ("toolUsePromptTokensDetails", TOOL),
];

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiUsageCodec;

pub(crate) static GEMINI_USAGE_CODEC: GeminiUsageCodec = GeminiUsageCodec;

fn count(value: &Value, key: &str) -> i32 {
    wide_count(value, key).min(i64::from(i32::MAX)) as i32
}

fn wide_count(value: &Value, key: &str) -> i64 {
    value
        .get(key)
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(i64::MAX as u64) as i64
}

fn generic(input: i32, read: i32, output: i32) -> CacheUsage {
    CacheUsage {
        total_input_tokens: input.saturating_add(read),
        input_tokens: input,
        cache_read_input_tokens: read,
        output_tokens: output,
        cache_creation_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

fn read(value: &Value) -> Option<CacheUsage> {
    value.as_object()?;
    let raw_read = wide_count(value, CACHED);
    let read = raw_read.min(i64::from(i32::MAX)) as i32;
    Some(generic(
        wide_count(value, PROMPT)
            .saturating_sub(raw_read)
            .max(0)
            .saturating_add(wide_count(value, TOOL))
            .min(i64::from(i32::MAX)) as i32,
        read,
        count(value, OUTPUT).saturating_add(count(value, THOUGHT)),
    ))
}

fn rounded_ratio(value: i64, numerator: i64, denominator: i128) -> i64 {
    if denominator <= 0 {
        return 0;
    }
    ((i128::from(value) * i128::from(numerator) + denominator / 2) / denominator)
        .clamp(0, i128::from(i64::MAX)) as i64
}

fn scale_details(value: &mut Value, field: &str, original: i64, target: i64) {
    if original == 0 {
        return;
    }
    let Some(items) = value.get_mut(field).and_then(Value::as_array_mut) else {
        return;
    };
    let indexes = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.is_object().then_some(index))
        .collect::<Vec<_>>();
    let Some((_, rest)) = indexes.split_last() else {
        return;
    };
    let mut scaled = indexes
        .iter()
        .map(|index| {
            rounded_ratio(
                target,
                wide_count(&items[*index], "tokenCount"),
                i128::from(original),
            )
        })
        .collect::<Vec<_>>();
    let prior: i128 = scaled[..rest.len()]
        .iter()
        .map(|amount| i128::from(*amount))
        .sum();
    let remainder = i128::from(target) - prior;
    scaled[rest.len()] = remainder.max(0) as i64;
    let mut deficit = remainder.saturating_neg().max(0);
    for amount in scaled[..rest.len()].iter_mut().rev() {
        let take = deficit.min(i128::from(*amount));
        *amount -= take as i64;
        deficit -= take;
    }
    for (index, amount) in indexes.into_iter().zip(scaled) {
        let item = items[index].as_object_mut().expect("selected object");
        if amount != 0 || item.contains_key("tokenCount") {
            item.insert("tokenCount".into(), amount.into());
        }
    }
}

fn write(value: &mut Value, usage: CacheUsage) -> Option<()> {
    let object = value.as_object()?;
    let input = usage
        .input_tokens
        .max(0)
        .saturating_add(usage.cache_creation_input_tokens.max(0));
    let read = usage.cache_read_input_tokens.max(0);
    let output = usage.output_tokens.max(0);
    let tool = if object.contains_key(TOOL) {
        count(value, TOOL).min(input)
    } else {
        0
    };
    let thoughts = if object.contains_key(THOUGHT) {
        rounded_ratio(
            i64::from(output),
            wide_count(value, THOUGHT),
            i128::from(wide_count(value, OUTPUT)) + i128::from(wide_count(value, THOUGHT)),
        )
        .min(i64::from(output)) as i32
    } else {
        0
    };
    let prompt = i64::from(input - tool) + i64::from(read);
    let new_counts = [
        (PROMPT, prompt),
        (CACHED, i64::from(read)),
        (TOOL, i64::from(tool)),
        (OUTPUT, i64::from(output - thoughts)),
    ];
    let originals = DETAILS.map(|(field, counter)| (field, wide_count(value, counter), counter));
    for (field, original, counter) in originals {
        let target = new_counts
            .iter()
            .find_map(|(key, count)| (*key == counter).then_some(*count))
            .expect("details counter");
        scale_details(value, field, original, target);
    }
    let object = value.as_object_mut()?;
    if read != 0 || object.contains_key(CACHED) {
        object.insert(CACHED.into(), read.into());
    }
    if object.contains_key(TOOL) {
        object.insert(TOOL.into(), tool.into());
    }
    if object.contains_key(THOUGHT) {
        object.insert(THOUGHT.into(), thoughts.into());
    }
    object.insert(PROMPT.into(), prompt.into());
    object.insert(OUTPUT.into(), (output - thoughts).into());
    object.insert(
        TOTAL.into(),
        (prompt + i64::from(tool) + i64::from(output)).into(),
    );
    Some(())
}

fn response_usage_mut(value: &mut Value) -> Option<&mut Value> {
    value.get_mut(SLOT).filter(|value| value.is_object())
}

impl UsageCodec for GeminiUsageCodec {
    fn stream_usage_commit_policy(&self) -> crate::platform::usage::StreamUsageCommitPolicy {
        crate::platform::usage::StreamUsageCommitPolicy::OnceAfterTerminal
    }
    fn event_may_have_usage(&self, event: &[u8]) -> bool {
        event
            .windows(SLOT.len())
            .any(|window| window == SLOT.as_bytes())
            || event.contains(&b'\\')
    }

    fn read_usage_value(&self, value: &Value) -> Option<CacheUsage> {
        read(value)
    }

    fn read_reported_usage(&self, value: &Value) -> Option<CacheUsage> {
        read(value)
    }

    fn projection_input(&self, value: &Value) -> (Option<CacheUsage>, i32, bool) {
        let usage = read(value);
        (
            usage,
            usage.map_or(0, |usage| usage.output_tokens),
            count(value, CACHED) > 0,
        )
    }

    fn write_usage_value(&self, value: &mut Value, usage: CacheUsage) -> Option<()> {
        write(value, usage)
    }

    fn repair_usage_fields(&self, value: &mut Value, input: Option<i32>, output: Option<i32>) {
        if input.is_none() && output.is_none() {
            return;
        }
        let Some(mut usage) = read(value) else {
            return;
        };
        if let Some(input) = input {
            usage.input_tokens = input.max(0);
        }
        if let Some(output) = output {
            usage.output_tokens = output.max(0);
        }
        let _ = write(value, usage);
    }

    fn repair_slot_mut<'a>(&self, value: &'a mut Value) -> Option<&'a mut Value> {
        response_usage_mut(value)
    }

    fn select_non_stream_candidate(&self, value: &Value) -> Option<(&'static str, &'static str)> {
        value
            .get(SLOT)?
            .is_object()
            .then_some(("$.usageMetadata", "/usageMetadata"))
    }

    fn body_usage_mut<'a>(&self, value: &'a mut Value) -> Option<&'a mut Value> {
        response_usage_mut(value)
    }

    fn write_body_usage(
        &self,
        value: &mut Value,
        usage: CacheUsage,
        _include_cache_creation_breakdown: bool,
    ) -> bool {
        let Some(object) = value.as_object_mut() else {
            return false;
        };
        let current = object
            .entry(SLOT)
            .or_insert_with(|| Value::Object(Map::new()));
        if !current.is_object() {
            *current = Value::Object(Map::new());
        }
        let before = current.clone();
        let _ = write(current, usage);
        *current != before
    }

    fn write_candidate_body_usage(
        &self,
        value: &mut Value,
        source_pointer: &str,
        usage: CacheUsage,
        include_cache_creation_breakdown: bool,
    ) -> bool {
        source_pointer == "/usageMetadata"
            && self.write_body_usage(value, usage, include_cache_creation_breakdown)
    }

    fn is_non_stream_response(&self, value: &Value) -> bool {
        value.as_object().is_some_and(|object| {
            !object.get("error").is_some_and(Value::is_object)
                && ["candidates", "promptFeedback", SLOT]
                    .iter()
                    .any(|field| object.contains_key(*field))
        })
    }

    fn estimate_non_stream_output(&self, value: &Value) -> Option<i32> {
        self.is_non_stream_response(value)
            .then(|| super::stream::estimate_output(value))
    }

    fn estimate_fallback_output(&self, value: &Value) -> Option<i32> {
        self.estimate_non_stream_output(value)
    }

    fn read_slots(&self, value: &Value) -> UsageSlots {
        let values = value
            .get(SLOT)
            .filter(|value| value.is_object())
            .map(|usage| UsageSlotValue {
                slot: UsageSlot::TopLevel,
                commit: if super::stream::is_terminal(value) {
                    CommitKind::Commit
                } else {
                    CommitKind::Observe
                },
                usage: read(usage),
            })
            .into_iter()
            .collect();
        UsageSlots { values }
    }

    fn slot_value_mut<'a>(&self, value: &'a mut Value, slot: UsageSlot) -> Option<&'a mut Value> {
        (slot == UsageSlot::TopLevel)
            .then(|| response_usage_mut(value))
            .flatten()
    }

    fn read_raw_patch(&self, value: &Value) -> UsagePatch {
        if !value.is_object() || !COUNTS.iter().any(|key| value.get(*key).is_some()) {
            return UsagePatch::default();
        }
        let usage = read(value).expect("object usage");
        // UsagePatch.total denotes cache creation, not the upstream totalTokenCount.
        UsagePatch {
            input: Some(usage.input_tokens),
            output: Some(usage.output_tokens),
            read: Some(usage.cache_read_input_tokens),
            total: Some(0),
            short: Some(0),
            long: Some(0),
        }
    }

    fn read_raw_response_patch(&self, value: &Value) -> UsagePatch {
        value
            .get(SLOT)
            .map(|value| self.read_raw_patch(value))
            .unwrap_or_default()
    }

    fn raw_response_usage<'a>(&self, value: &'a Value) -> Option<&'a Value> {
        value.get(SLOT).filter(|usage| usage.is_object())
    }

    fn normalize(&self, value: &mut Value) -> NormalizedUsageValue {
        NormalizedUsageValue {
            usage: read(value),
            changed: false,
        }
    }

    fn merge(&self, existing: Option<CacheUsage>, incoming: CacheUsage) -> CacheUsage {
        let incoming = generic(
            incoming.input_tokens.max(0),
            incoming.cache_read_input_tokens.max(0),
            incoming.output_tokens.max(0),
        );
        let Some(existing) = existing else {
            return incoming;
        };
        generic(
            existing.input_tokens.max(incoming.input_tokens),
            existing
                .cache_read_input_tokens
                .max(incoming.cache_read_input_tokens),
            existing.output_tokens.max(incoming.output_tokens),
        )
    }
}

#[cfg(test)]
#[path = "tests/usage.rs"]
mod tests;
