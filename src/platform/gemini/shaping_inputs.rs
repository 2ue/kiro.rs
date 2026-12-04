use std::any::Any;

use bytes::Bytes;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::common::contracts::cache::CacheBlock;
use crate::common::contracts::facts::RequestFacts;
use crate::common::contracts::usage::{CacheWriteTtl, RequestCacheTtl};
use crate::common::tokens;
use crate::platform::{CacheBlockStrategy, ShapingInputs};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiShapingInputs;

pub(crate) static GEMINI_SHAPING_INPUTS: GeminiShapingInputs = GeminiShapingInputs;

fn array(value: Option<&Value>) -> &[Value] {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}
fn messages(value: &Value) -> &[Value] {
    array(value.get("contents"))
}
fn system_parts(value: &Value) -> &[Value] {
    array(value.pointer("/systemInstruction/parts"))
}
fn text_tokens(text: &str) -> i32 {
    tokens::count_tokens(text).min(i32::MAX as u64) as i32
}
fn json_tokens(value: &Value) -> i32 {
    text_tokens(&serde_json::to_string(value).unwrap_or_default())
}

fn part_tokens(part: &Value) -> i32 {
    let mut count = part
        .get("text")
        .and_then(Value::as_str)
        .map_or(0, text_tokens);
    for (kind, payload) in [("functionCall", "args"), ("functionResponse", "response")] {
        if let Some(function) = part.get(kind) {
            count = count.saturating_add(
                function
                    .get("name")
                    .and_then(Value::as_str)
                    .map_or(0, text_tokens),
            );
            if let Some(value) = function.get(payload) {
                count = count.saturating_add(json_tokens(value));
            }
        }
    }
    for pointer in ["/executableCode/code", "/codeExecutionResult/output"] {
        count = count.saturating_add(
            part.pointer(pointer)
                .and_then(Value::as_str)
                .map_or(0, text_tokens),
        );
    }
    if let Some(data) = part.pointer("/inlineData/data").and_then(Value::as_str) {
        count = count.saturating_add(
            tokens::estimate_image_tokens_from_base64_or_data_url(data).min(i32::MAX as u64) as i32,
        );
    }
    if part.get("fileData").is_some_and(Value::is_object) {
        count = count.saturating_add(tokens::DEFAULT_IMAGE_TOKENS.min(i32::MAX as u64) as i32);
    }
    count
}

pub(crate) fn input_tokens(value: &Value) -> i32 {
    let value = value
        .get("generateContentRequest")
        .filter(|value| value.is_object())
        .unwrap_or(value);
    let mut count = system_parts(value).iter().fold(0_i32, |sum, part| {
        sum.saturating_add(
            part.get("text")
                .and_then(Value::as_str)
                .map_or(0, text_tokens),
        )
    });
    for message in messages(value) {
        for part in array(message.get("parts")) {
            count = count.saturating_add(part_tokens(part));
        }
    }
    for tool in array(value.get("tools")) {
        count = count.saturating_add(json_tokens(tool));
    }
    count
}

fn sorted_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), sorted_json(&object[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_json).collect()),
        other => other.clone(),
    }
}

pub(crate) fn conversation_id(value: &Value) -> String {
    let first_user = messages(value)
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    let selected = if let Some(user) = first_user {
        json!({"systemInstruction":value.get("systemInstruction"),"tools":value.get("tools"),"first_user_message":user})
    } else {
        json!({"systemInstruction":value.get("systemInstruction"),"tools":value.get("tools"),"contents":value.get("contents")})
    };
    let mut hash = Sha256::new();
    hash.update(b"claude-pool:gemini:conversation-id:v1:");
    hash.update(serde_json::to_vec(&sorted_json(&selected)).unwrap_or_default());
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn block(value: Value, is_message_end: bool) -> CacheBlock {
    let canonical = serde_json::to_string(&sorted_json(&value)).unwrap_or_default();
    CacheBlock {
        tokens: text_tokens(&canonical),
        value,
        ttl: None,
        is_message_end,
    }
}

fn add_message(blocks: &mut Vec<CacheBlock>, message: &Value) {
    let parts = array(message.get("parts"));
    for (index, part) in parts.iter().enumerate() {
        blocks.push(block(
            json!({"kind":"message","role":message.get("role"),"part":part}),
            index + 1 == parts.len(),
        ));
    }
}

fn add_current_prefix(blocks: &mut Vec<CacheBlock>, message: &Value, limit: i32) {
    if limit <= 0 {
        return;
    }
    let text = array(message.get("parts"))
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut end = trimmed.len();
    loop {
        let prefix = trimmed[..end].trim_end();
        if prefix.is_empty() {
            return;
        }
        let candidate = block(
            json!({"kind":"current_user_stable_prefix","role":"user","part":{"text":prefix}}),
            true,
        );
        if candidate.tokens <= limit {
            blocks.push(candidate);
            return;
        }
        let next = end.saturating_mul(9) / 10;
        if next == end || next == 0 {
            return;
        }
        end = next;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
    }
}

pub(crate) fn cache_blocks(value: &Value, strategy: CacheBlockStrategy) -> Vec<CacheBlock> {
    let mut blocks = Vec::new();
    let messages = messages(value);
    let last_user = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    let (prelude, tools, system, history, history_limit, current_prefix) = match strategy {
        CacheBlockStrategy::Full => (true, true, true, messages.len(), 0, None),
        CacheBlockStrategy::PrefixTool(policy) => {
            let policy = policy.normalized();
            (
                false,
                true,
                true,
                messages.len().saturating_sub(1),
                0,
                policy
                    .cache_current_user_stable_prefix
                    .then_some(policy.current_user_stable_prefix_max_tokens),
            )
        }
        CacheBlockStrategy::StableSegment(policy) => {
            let policy = policy.normalized();
            (
                true,
                policy.include_tools,
                policy.include_system,
                if policy.include_history {
                    last_user.unwrap_or(messages.len())
                } else {
                    0
                },
                policy.history_message_limit,
                policy
                    .cache_current_user_stable_prefix
                    .then_some(policy.current_user_stable_prefix_max_tokens),
            )
        }
    };
    if prelude {
        blocks.push(block(
            json!({"kind":"request_prelude","toolConfig":value.get("toolConfig")}),
            false,
        ));
    }
    if tools {
        for tool in array(value.get("tools")) {
            blocks.push(block(json!({"kind":"tool","tool":tool}), false));
        }
    }
    if system {
        for part in system_parts(value) {
            blocks.push(block(json!({"kind":"system","part":part}), false));
        }
    }
    let start = if history_limit == 0 {
        0
    } else {
        history.saturating_sub(history_limit)
    };
    for (index, message) in messages[..history].iter().enumerate().skip(start) {
        if current_prefix.is_some_and(|limit| limit > 0) && Some(index) == last_user {
            continue;
        }
        add_message(&mut blocks, message);
    }
    if let (Some(limit), Some(index)) = (current_prefix.filter(|limit| *limit > 0), last_user) {
        add_current_prefix(&mut blocks, &messages[index], limit);
    }
    blocks
}

impl ShapingInputs for GeminiShapingInputs {
    fn implicit_cache_profile(&self) -> bool {
        true
    }

    fn canonicalization_mode(&self) -> crate::common::cache_value::CacheCanonicalizationMode {
        crate::common::cache_value::CacheCanonicalizationMode::Exact
    }

    fn conversation_id(&self, facts: &RequestFacts, body: &Bytes) -> Option<String> {
        super::request_cache::source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.for_body(body))
            .filter(|cache| cache.payload().is_object())
            .map(|cache| conversation_id(cache.payload()))
            .or_else(|| {
                serde_json::from_slice::<Value>(body)
                    .ok()
                    .filter(Value::is_object)
                    .map(|value| conversation_id(&value))
            })
    }
    fn conversation_id_from_cache(&self, cache: &(dyn Any + Send + Sync)) -> Option<String> {
        super::request_cache::payload_from_cache(cache).map(conversation_id)
    }
    fn input_tokens(&self, facts: &RequestFacts, body: &Bytes) -> i32 {
        super::request_cache::source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.for_body(body))
            .filter(|cache| cache.payload().is_object())
            .map(|cache| input_tokens(cache.payload()))
            .or_else(|| {
                serde_json::from_slice::<Value>(body)
                    .ok()
                    .filter(Value::is_object)
                    .map(|value| input_tokens(&value))
            })
            .unwrap_or(0)
    }
    fn input_tokens_from_cache(&self, cache: &(dyn Any + Send + Sync)) -> i32 {
        super::request_cache::payload_from_cache(cache).map_or(0, input_tokens)
    }
    fn cache_blocks(&self, body: &Bytes, strategy: CacheBlockStrategy) -> Option<Vec<CacheBlock>> {
        let value: Value = serde_json::from_slice(body).ok()?;
        value.is_object().then(|| cache_blocks(&value, strategy))
    }
    fn cache_blocks_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        strategy: CacheBlockStrategy,
    ) -> Option<Vec<CacheBlock>> {
        super::request_cache::payload_from_cache(cache).map(|value| cache_blocks(value, strategy))
    }
    fn qualifies_for_cache(&self, body: &Bytes, _strict: bool, model: &str) -> bool {
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            return false;
        };
        value.is_object()
            && cache_blocks(&value, CacheBlockStrategy::Full)
                .iter()
                .fold(0_i32, |sum, block| sum.saturating_add(block.tokens))
                >= self.min_cacheable_tokens(model)
    }
    fn qualifies_for_cache_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        _strict: bool,
        _top_level_marker: bool,
        model: &str,
    ) -> bool {
        super::request_cache::payload_from_cache(cache).is_some_and(|value| {
            cache_blocks(value, CacheBlockStrategy::Full)
                .iter()
                .fold(0_i32, |sum, block| sum.saturating_add(block.tokens))
                >= self.min_cacheable_tokens(model)
        })
    }
    fn min_cacheable_tokens(&self, model: &str) -> i32 {
        let normalized = super::models::normalize(model);
        if normalized.starts_with("gemini-2.5") {
            2048
        } else {
            4096
        }
    }
    fn request_cache_ttl(&self, _body: &Bytes) -> RequestCacheTtl {
        RequestCacheTtl(None)
    }
    fn request_cache_ttl_from_cache(
        &self,
        _cache: &(dyn Any + Send + Sync),
        _top_level: Option<CacheWriteTtl>,
    ) -> RequestCacheTtl {
        RequestCacheTtl(None)
    }
    fn suppress_first_turn_fallback_read_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
    ) -> bool {
        super::request_cache::payload_from_cache(cache).is_some_and(|value| {
            messages(value)
                .iter()
                .filter(|message| message.get("role").and_then(Value::as_str) == Some("user"))
                .count()
                <= 1
        })
    }
    fn canonical_ignored_keys(&self) -> &'static [&'static str] {
        &[]
    }
}

#[cfg(test)]
#[path = "tests/shaping_inputs.rs"]
mod tests;
