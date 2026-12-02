use std::any::Any;
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde_json::{Value, json};

use crate::anthropic::types::{Message, MessagesRequest, SystemMessage, Tool};
use crate::common::contracts::cache::CacheBlock;
use crate::common::contracts::facts::RequestFacts;
use crate::common::contracts::usage::{CacheWriteTtl, RequestCacheTtl};
use crate::common::tokens as token;
use crate::config::{PrefixToolCachePolicy, StableSegmentCachePolicy};
use crate::platform::{CacheBlockStrategy, ShapingInputs};

const DEFAULT_PROMPT_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const HOUR_PROMPT_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const DEFAULT_MIN_CACHEABLE_TOKENS: i32 = 1024;
const EXTENDED_MIN_CACHEABLE_TOKENS: i32 = 4096;
const HAIKU_3_MIN_CACHEABLE_TOKENS: i32 = 2048;

fn canonicalize_cache_value(value: &Value) -> String {
    crate::common::cache_value::canonicalize_cache_value(value, &["cache_control"])
}

pub(crate) fn flatten_cache_blocks(req: &MessagesRequest) -> Vec<CacheBlock> {
    let mut blocks = Vec::new();
    let prelude = serde_json::json!({
        "kind": "request_prelude",
        "tool_choice": req.tool_choice,
    });
    append_cache_block(&mut blocks, prelude, false);

    if let Some(tools) = &req.tools {
        for tool in tools {
            append_tool_block(&mut blocks, tool);
        }
    }

    if let Some(system) = &req.system {
        for block in system {
            append_system_block(&mut blocks, block);
        }
    }

    for msg in &req.messages {
        append_message_blocks(&mut blocks, msg);
    }

    blocks
}

pub(crate) fn prefix_tool_cache_blocks(
    req: &MessagesRequest,
    policy: PrefixToolCachePolicy,
) -> Vec<CacheBlock> {
    let mut blocks = Vec::new();
    let policy = policy.normalized();

    if let Some(tools) = &req.tools {
        for tool in tools {
            append_tool_block(&mut blocks, tool);
        }
    }

    if let Some(system) = &req.system {
        let start = system
            .iter()
            .position(|block| block.cache_control.is_some())
            .unwrap_or(0);
        for block in system.iter().skip(start) {
            append_system_block(&mut blocks, block);
        }
    }

    if let Some(block) = blocks.last_mut() {
        block.ttl = Some(block.ttl.unwrap_or(DEFAULT_PROMPT_CACHE_TTL));
    }

    let cache_current_user_prefix =
        policy.cache_current_user_stable_prefix && policy.current_user_stable_prefix_max_tokens > 0;
    let last_message_idx = req.messages.len().saturating_sub(1);
    for (idx, msg) in req.messages.iter().enumerate() {
        if cache_current_user_prefix
            && idx == last_message_idx
            && msg.role == "user"
            && !message_has_explicit_cache_control(msg)
        {
            append_prefix_tool_current_user_stable_prefix_block(&mut blocks, msg, policy);
            continue;
        }
        append_prefix_tool_message_blocks(&mut blocks, msg, idx != last_message_idx);
    }

    blocks
}

pub(crate) fn stable_segment_cache_blocks(
    req: &MessagesRequest,
    policy: StableSegmentCachePolicy,
) -> Vec<CacheBlock> {
    let mut blocks = Vec::new();
    let policy = policy.normalized();
    let honor_explicit = policy.honor_explicit_cache_control;

    let prelude = serde_json::json!({
        "kind": "request_prelude",
        "tool_choice": req.tool_choice,
    });
    append_stable_segment_cache_block(&mut blocks, prelude, None, honor_explicit, false);

    if policy.include_tools
        && let Some(tools) = &req.tools
    {
        for tool in tools {
            append_stable_segment_tool_block(&mut blocks, tool, policy);
        }
    }

    if policy.include_system
        && let Some(system) = &req.system
    {
        for block in system {
            append_stable_segment_system_block(&mut blocks, block, policy);
        }
    }

    if policy.include_history {
        let history_end = if req
            .messages
            .last()
            .is_some_and(|msg| msg.role.eq_ignore_ascii_case("user"))
        {
            req.messages.len().saturating_sub(1)
        } else {
            req.messages.len()
        };
        let history = &req.messages[..history_end];
        let start = if policy.history_message_limit == 0 {
            0
        } else {
            history.len().saturating_sub(policy.history_message_limit)
        };
        for msg in &history[start..] {
            append_stable_segment_message_blocks(
                &mut blocks,
                msg,
                policy.auto_cache_history_message_ends,
                policy,
            );
        }
    }

    if policy.cache_current_user_stable_prefix
        && policy.current_user_stable_prefix_max_tokens > 0
        && req
            .messages
            .last()
            .is_some_and(|msg| msg.role.eq_ignore_ascii_case("user"))
        && let Some(msg) = req.messages.last()
        && !message_has_explicit_cache_control(msg)
    {
        append_current_user_stable_prefix_block(
            &mut blocks,
            msg,
            policy.current_user_stable_prefix_max_tokens,
            stable_segment_default_ttl(policy),
        );
    }

    blocks
}

fn append_tool_block(blocks: &mut Vec<CacheBlock>, tool: &Tool) {
    let mut value = serde_json::json!({
        "kind": "tool",
        "type": tool.tool_type,
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.input_schema,
        "max_uses": tool.max_uses,
    });
    if let Some(cache_control) = &tool.cache_control {
        value["cache_control"] = cache_control.clone();
    }
    append_cache_block(blocks, value, false);
}

fn append_stable_segment_tool_block(
    blocks: &mut Vec<CacheBlock>,
    tool: &Tool,
    policy: StableSegmentCachePolicy,
) {
    let mut value = serde_json::json!({
        "kind": "tool",
        "type": tool.tool_type,
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.input_schema,
        "max_uses": tool.max_uses,
    });
    if policy.honor_explicit_cache_control
        && let Some(cache_control) = &tool.cache_control
    {
        value["cache_control"] = cache_control.clone();
    }
    let explicit_ttl = tool
        .cache_control
        .as_ref()
        .filter(|_| policy.honor_explicit_cache_control)
        .and_then(|cache_control| stable_segment_explicit_ttl(cache_control, policy));
    let ttl = explicit_ttl.or_else(|| {
        policy
            .auto_cache_tools
            .then(|| stable_segment_default_ttl(policy))
    });
    append_stable_segment_cache_block(
        blocks,
        value,
        ttl,
        policy.honor_explicit_cache_control,
        false,
    );
}

fn append_system_block(blocks: &mut Vec<CacheBlock>, system: &SystemMessage) {
    let mut block = serde_json::json!({
        "type": "text",
        "text": system.text,
    });
    if let Some(cache_control) = &system.cache_control {
        block["cache_control"] = cache_control.clone();
    }

    let value = serde_json::json!({
        "kind": "system",
        "block": block
    });
    append_cache_block(blocks, value, false);
}

fn append_stable_segment_system_block(
    blocks: &mut Vec<CacheBlock>,
    system: &SystemMessage,
    policy: StableSegmentCachePolicy,
) {
    let mut block = serde_json::json!({
        "type": "text",
        "text": system.text,
    });
    if policy.honor_explicit_cache_control
        && let Some(cache_control) = &system.cache_control
    {
        block["cache_control"] = cache_control.clone();
    }

    let value = serde_json::json!({
        "kind": "system",
        "block": block
    });
    let explicit_ttl = system
        .cache_control
        .as_ref()
        .filter(|_| policy.honor_explicit_cache_control)
        .and_then(|cache_control| stable_segment_explicit_ttl(cache_control, policy));
    let ttl = explicit_ttl.or_else(|| {
        policy
            .auto_cache_system
            .then(|| stable_segment_default_ttl(policy))
    });
    append_stable_segment_cache_block(
        blocks,
        value,
        ttl,
        policy.honor_explicit_cache_control,
        false,
    );
}

fn append_message_blocks(blocks: &mut Vec<CacheBlock>, msg: &Message) {
    match &msg.content {
        Value::String(text) => {
            let value = serde_json::json!({
                "kind": "message",
                "role": msg.role,
                "block": {
                    "type": "text",
                    "text": text,
                }
            });
            append_cache_block(blocks, value, true);
        }
        Value::Array(items) => {
            let last_idx = items.len().saturating_sub(1);
            for (idx, item) in items.iter().enumerate() {
                let value = serde_json::json!({
                    "kind": "message",
                    "role": msg.role,
                    "block": item,
                });
                append_cache_block(blocks, value, idx == last_idx);
            }
        }
        other if !other.is_null() => {
            let value = serde_json::json!({
                "kind": "message",
                "role": msg.role,
                "block": other,
            });
            append_cache_block(blocks, value, true);
        }
        _ => {}
    }
}

fn append_stable_segment_message_blocks(
    blocks: &mut Vec<CacheBlock>,
    msg: &Message,
    auto_breakpoint_at_message_end: bool,
    policy: StableSegmentCachePolicy,
) {
    match &msg.content {
        Value::String(text) => {
            let value = serde_json::json!({
                "kind": "message",
                "role": msg.role,
                "block": {
                    "type": "text",
                    "text": text,
                }
            });
            append_stable_segment_cache_block(
                blocks,
                value,
                auto_breakpoint_at_message_end.then(|| stable_segment_default_ttl(policy)),
                policy.honor_explicit_cache_control,
                false,
            );
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let value = serde_json::json!({
                    "kind": "message",
                    "role": msg.role,
                    "block": item,
                });
                let explicit_ttl = item
                    .get("cache_control")
                    .filter(|_| policy.honor_explicit_cache_control)
                    .and_then(|cache_control| stable_segment_explicit_ttl(cache_control, policy));
                let ttl = explicit_ttl.or_else(|| {
                    (auto_breakpoint_at_message_end && idx + 1 == items.len())
                        .then(|| stable_segment_default_ttl(policy))
                });
                append_stable_segment_cache_block(
                    blocks,
                    value,
                    ttl,
                    policy.honor_explicit_cache_control,
                    false,
                );
            }
        }
        other if !other.is_null() => {
            let value = serde_json::json!({
                "kind": "message",
                "role": msg.role,
                "block": other,
            });
            let explicit_ttl = other
                .get("cache_control")
                .filter(|_| policy.honor_explicit_cache_control)
                .and_then(|cache_control| stable_segment_explicit_ttl(cache_control, policy));
            let ttl = explicit_ttl.or_else(|| {
                auto_breakpoint_at_message_end.then(|| stable_segment_default_ttl(policy))
            });
            append_stable_segment_cache_block(
                blocks,
                value,
                ttl,
                policy.honor_explicit_cache_control,
                false,
            );
        }
        _ => {}
    }
}

fn append_prefix_tool_message_blocks(
    blocks: &mut Vec<CacheBlock>,
    msg: &Message,
    auto_breakpoint_at_message_end: bool,
) {
    match &msg.content {
        Value::String(text) => {
            let value = serde_json::json!({
                "kind": "message",
                "role": msg.role,
                "block": {
                    "type": "text",
                    "text": text,
                }
            });
            append_cache_block_with_forced_ttl(
                blocks,
                value,
                Some(DEFAULT_PROMPT_CACHE_TTL).filter(|_| auto_breakpoint_at_message_end),
            );
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let value = serde_json::json!({
                    "kind": "message",
                    "role": msg.role,
                    "block": item,
                });
                let explicit_ttl = item
                    .get("cache_control")
                    .and_then(extract_prompt_cache_ttl)
                    .or_else(|| {
                        (auto_breakpoint_at_message_end && idx + 1 == items.len())
                            .then_some(DEFAULT_PROMPT_CACHE_TTL)
                    });
                append_cache_block_with_forced_ttl(blocks, value, explicit_ttl);
            }
        }
        other if !other.is_null() => {
            let value = serde_json::json!({
                "kind": "message",
                "role": msg.role,
                "block": other,
            });
            let explicit_ttl = other
                .get("cache_control")
                .and_then(extract_prompt_cache_ttl)
                .or_else(|| auto_breakpoint_at_message_end.then_some(DEFAULT_PROMPT_CACHE_TTL));
            append_cache_block_with_forced_ttl(blocks, value, explicit_ttl);
        }
        _ => {}
    }
}

fn message_has_explicit_cache_control(msg: &Message) -> bool {
    match &msg.content {
        Value::Array(items) => items.iter().any(|item| item.get("cache_control").is_some()),
        other => other.get("cache_control").is_some(),
    }
}

fn append_prefix_tool_current_user_stable_prefix_block(
    blocks: &mut Vec<CacheBlock>,
    msg: &Message,
    policy: PrefixToolCachePolicy,
) {
    let max_tokens = policy.current_user_stable_prefix_max_tokens.max(0);
    append_current_user_stable_prefix_block(blocks, msg, max_tokens, DEFAULT_PROMPT_CACHE_TTL);
}

fn append_current_user_stable_prefix_block(
    blocks: &mut Vec<CacheBlock>,
    msg: &Message,
    max_tokens: i32,
    ttl: Duration,
) {
    if max_tokens <= 0 {
        return;
    }

    let Some(prefix_text) = current_user_stable_prefix_text(&msg.content, max_tokens) else {
        return;
    };
    if prefix_text.trim().is_empty() {
        return;
    }

    let value = serde_json::json!({
        "kind": "current_user_stable_prefix",
        "role": msg.role,
        "block": {
            "type": "text",
            "text": prefix_text,
        }
    });
    let Some(value) = shrink_current_user_prefix_value_to_token_cap(value, max_tokens) else {
        return;
    };
    append_cache_block_with_forced_ttl(blocks, value, Some(ttl));
}

fn shrink_current_user_prefix_value_to_token_cap(
    mut value: Value,
    max_tokens: i32,
) -> Option<Value> {
    if max_tokens <= 0 {
        return None;
    }
    loop {
        let canonical = canonicalize_cache_value(&value);
        if token::count_tokens(&canonical) as i32 <= max_tokens {
            return Some(value);
        }

        let text = value
            .get_mut("block")
            .and_then(|block| block.get_mut("text"))
            .and_then(|text| text.as_str())?
            .to_string();
        let next_len = text.len().saturating_mul(9) / 10;
        if next_len == 0 {
            return None;
        }
        let mut end = next_len;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        let next = text[..end].trim_end();
        if next.is_empty() {
            return None;
        }
        value["block"]["text"] = Value::String(next.to_string());
    }
}

fn current_user_stable_prefix_text(content: &Value, max_tokens: i32) -> Option<String> {
    match content {
        Value::String(text) => stable_prefix_text_with_token_cap(text, max_tokens),
        Value::Array(items) => {
            let text = items
                .iter()
                .filter_map(|item| {
                    (item.get("type").and_then(|value| value.as_str()) == Some("text"))
                        .then(|| item.get("text").and_then(|value| value.as_str()))
                        .flatten()
                })
                .collect::<Vec<_>>()
                .join("\n");
            stable_prefix_text_with_token_cap(&text, max_tokens)
        }
        _ => None,
    }
}

fn stable_prefix_text_with_token_cap(text: &str, max_tokens: i32) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_tokens <= 0 {
        return None;
    }
    let full_tokens = token::count_tokens(trimmed) as i32;
    if full_tokens <= max_tokens {
        return Some(trimmed.to_string());
    }

    let max_chars = (((trimmed.len() as f64) * (max_tokens as f64 / full_tokens as f64)).floor()
        as usize)
        .max(1)
        .min(trimmed.len());
    let mut end = max_chars;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let mut prefix = trimmed[..end].trim_end().to_string();
    while !prefix.is_empty() && token::count_tokens(&prefix) as i32 > max_tokens {
        let next_len = prefix.len().saturating_mul(9) / 10;
        if next_len == 0 {
            return None;
        }
        let mut next_end = next_len.min(prefix.len());
        while next_end > 0 && !prefix.is_char_boundary(next_end) {
            next_end -= 1;
        }
        prefix = prefix[..next_end].trim_end().to_string();
    }
    (!prefix.is_empty()).then_some(prefix)
}

fn append_cache_block(blocks: &mut Vec<CacheBlock>, value: Value, is_message_end: bool) {
    let block_value = value.get("block").unwrap_or(&value);
    if is_anthropic_billing_header_block(block_value) {
        return;
    }

    let ttl = extract_prompt_cache_ttl(block_value);
    let canonical = canonicalize_cache_value(&value);
    let tokens = token::count_tokens(&canonical) as i32;
    blocks.push(CacheBlock {
        value,
        tokens,
        ttl,
        is_message_end,
    });
}

fn append_cache_block_with_forced_ttl(
    blocks: &mut Vec<CacheBlock>,
    value: Value,
    forced_ttl: Option<Duration>,
) {
    let block_value = value.get("block").unwrap_or(&value);
    if is_anthropic_billing_header_block(block_value) {
        return;
    }

    let ttl = forced_ttl.or_else(|| extract_prompt_cache_ttl(block_value));
    let canonical = canonicalize_cache_value(&value);
    let tokens = token::count_tokens(&canonical) as i32;
    blocks.push(CacheBlock {
        value,
        tokens,
        ttl,
        is_message_end: false,
    });
}

fn append_stable_segment_cache_block(
    blocks: &mut Vec<CacheBlock>,
    mut value: Value,
    ttl: Option<Duration>,
    honor_explicit_cache_control: bool,
    is_message_end: bool,
) {
    if !honor_explicit_cache_control {
        strip_cache_control_from_value(&mut value);
    }
    let block_value = value.get("block").unwrap_or(&value);
    if is_anthropic_billing_header_block(block_value) {
        return;
    }

    let ttl = ttl.or_else(|| {
        honor_explicit_cache_control
            .then(|| extract_prompt_cache_ttl(block_value))
            .flatten()
    });
    let canonical = canonicalize_cache_value(&value);
    let tokens = token::count_tokens(&canonical) as i32;
    blocks.push(CacheBlock {
        value,
        tokens,
        ttl,
        is_message_end,
    });
}

fn strip_cache_control_from_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("cache_control");
            for nested in map.values_mut() {
                strip_cache_control_from_value(nested);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_cache_control_from_value(item);
            }
        }
        _ => {}
    }
}

fn extract_prompt_cache_ttl(value: &Value) -> Option<Duration> {
    let cache = value.get("cache_control")?;
    if cache.is_null() {
        return None;
    }
    let cache_type = cache.get("type").and_then(|v| v.as_str())?;
    if !cache_type.eq_ignore_ascii_case("ephemeral") {
        return None;
    }
    let ttl = cache
        .get("ttl")
        .and_then(parse_ttl)
        .unwrap_or(DEFAULT_PROMPT_CACHE_TTL);
    Some(normalize_ttl(ttl))
}

fn stable_segment_explicit_ttl(
    value: &Value,
    policy: StableSegmentCachePolicy,
) -> Option<Duration> {
    let ttl = if value.get("cache_control").is_some() {
        extract_prompt_cache_ttl(value)
    } else {
        let wrapped = serde_json::json!({ "cache_control": value });
        extract_prompt_cache_ttl(&wrapped)
    }?;
    if ttl >= HOUR_PROMPT_CACHE_TTL {
        Some(stable_segment_extended_ttl(policy))
    } else {
        Some(stable_segment_default_ttl(policy))
    }
}

fn stable_segment_default_ttl(policy: StableSegmentCachePolicy) -> Duration {
    Duration::from_secs(policy.normalized().default_ttl_secs)
}

fn stable_segment_extended_ttl(policy: StableSegmentCachePolicy) -> Duration {
    Duration::from_secs(policy.normalized().extended_ttl_secs)
}

fn parse_ttl(value: &Value) -> Option<Duration> {
    match value {
        Value::Number(n) => n.as_u64().map(Duration::from_secs),
        Value::String(s) => {
            let trimmed = s.trim().to_lowercase();
            if let Some(raw) = trimmed.strip_suffix('h') {
                raw.parse::<u64>()
                    .ok()
                    .map(|hours| Duration::from_secs(hours * 60 * 60))
            } else if let Some(raw) = trimmed.strip_suffix('m') {
                raw.parse::<u64>()
                    .ok()
                    .map(|mins| Duration::from_secs(mins * 60))
            } else if let Some(raw) = trimmed.strip_suffix('s') {
                raw.parse::<u64>().ok().map(Duration::from_secs)
            } else {
                trimmed.parse::<u64>().ok().map(Duration::from_secs)
            }
        }
        _ => None,
    }
}

fn normalize_ttl(ttl: Duration) -> Duration {
    if ttl > DEFAULT_PROMPT_CACHE_TTL {
        HOUR_PROMPT_CACHE_TTL
    } else {
        DEFAULT_PROMPT_CACHE_TTL
    }
}

pub(crate) fn is_first_turn(req: &MessagesRequest) -> bool {
    !req.messages
        .iter()
        .any(|message| message.role.eq_ignore_ascii_case("assistant"))
}

pub(crate) fn has_metadata_conversation_id(req: &MessagesRequest) -> bool {
    req.metadata
        .as_ref()
        .and_then(|metadata| metadata.user_id.as_deref())
        .is_some_and(metadata_user_id_has_session_id)
}

fn metadata_user_id_has_session_id(user_id: &str) -> bool {
    if let Ok(json) = serde_json::from_str::<Value>(user_id) {
        if json
            .get("session_id")
            .and_then(|value| value.as_str())
            .is_some_and(is_valid_uuid)
        {
            return true;
        }
    }

    user_id.find("session_").is_some_and(|pos| {
        let session_part = &user_id[pos + 8..];
        session_part.len() >= 36 && is_valid_uuid(&session_part[..36])
    })
}

fn is_valid_uuid(value: &str) -> bool {
    if value.len() != 36 {
        return false;
    }
    for (idx, byte) in value.bytes().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if byte != b'-' {
                return false;
            }
        } else if !byte.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

pub(crate) fn request_qualifies_for_prompt_cache(
    req: &MessagesRequest,
    top_level_cache_control: bool,
    cache_model: &str,
) -> bool {
    let blocks = flatten_cache_blocks(req);
    let total_tokens: i32 = blocks.iter().map(|block| block.tokens).sum();
    // Automatic caching puts the breakpoint on the last cacheable block, so the whole request
    // counts as the cached prefix.
    let cached_prefix_tokens = if top_level_cache_control {
        total_tokens
    } else {
        let Some(last_breakpoint) = blocks.iter().rposition(|block| block.ttl.is_some()) else {
            return false;
        };
        blocks[..=last_breakpoint]
            .iter()
            .map(|block| block.tokens)
            .sum()
    };
    cached_prefix_tokens >= min_cacheable_tokens_for_model(cache_model)
}

pub(crate) fn min_cacheable_tokens_for_model(model: &str) -> i32 {
    let model = model.to_lowercase().replace('_', "-");
    if model.contains("haiku") {
        if model.contains("3-5") || model.contains("3.5") {
            HAIKU_3_MIN_CACHEABLE_TOKENS
        } else {
            EXTENDED_MIN_CACHEABLE_TOKENS
        }
    } else if model.contains("opus")
        && (model == "opus"
            || model == "opusplan"
            || model.contains("4-5")
            || model.contains("4.5")
            || model.contains("4-6")
            || model.contains("4.6")
            || model.contains("4-7")
            || model.contains("4.7"))
    {
        EXTENDED_MIN_CACHEABLE_TOKENS
    } else {
        DEFAULT_MIN_CACHEABLE_TOKENS
    }
}

fn is_anthropic_billing_header_block(value: &Value) -> bool {
    if let Some(block) = value.get("block") {
        return is_anthropic_billing_header_block(block);
    }

    let Some(obj) = value.as_object() else {
        return false;
    };
    if let Some(kind) = obj.get("type").and_then(|v| v.as_str()) {
        if kind != "text" {
            return false;
        }
    }
    obj.get("text")
        .and_then(|v| v.as_str())
        .map(|text| {
            text.trim_start()
                .to_lowercase()
                .starts_with("x-anthropic-billing-header:")
        })
        .unwrap_or(false)
}

fn cached_request_payload(cache: &(dyn Any + Send + Sync)) -> Option<&MessagesRequest> {
    cache.downcast_ref::<MessagesRequest>().or_else(|| {
        cache
            .downcast_ref::<Arc<MessagesRequest>>()
            .map(Arc::as_ref)
    })
}

fn request_payload<'a>(facts: &'a RequestFacts, body: &Bytes) -> Option<Cow<'a, MessagesRequest>> {
    cached_request_payload(facts.platform_cache.as_ref())
        .map(Cow::Borrowed)
        .or_else(|| serde_json::from_slice(body).ok().map(Cow::Owned))
}

fn request_cache_blocks(
    payload: &MessagesRequest,
    strategy: CacheBlockStrategy,
) -> Vec<CacheBlock> {
    match strategy {
        CacheBlockStrategy::Full => flatten_cache_blocks(payload),
        CacheBlockStrategy::PrefixTool(policy) => prefix_tool_cache_blocks(payload, policy),
        CacheBlockStrategy::StableSegment(policy) => stable_segment_cache_blocks(payload, policy),
    }
}

impl RequestCacheTtl {
    /// TTL set by one `cache_control` object (`{"type":"ephemeral","ttl":"1h"}`).
    pub fn from_cache_control(cache_control: &serde_json::Value) -> Option<CacheWriteTtl> {
        Self::ttl_of_holder(&json!({ "cache_control": cache_control }))
    }

    fn ttl_of_holder(value: &serde_json::Value) -> Option<CacheWriteTtl> {
        let ttl = value.get("cache_control")?.get("ttl")?;
        let seconds = match ttl {
            serde_json::Value::Number(n) => n.as_u64()?,
            serde_json::Value::String(text) => {
                let text = text.trim().to_ascii_lowercase();
                if let Some(hours) = text.strip_suffix('h') {
                    hours.trim().parse::<u64>().ok()? * 3600
                } else if let Some(minutes) = text.strip_suffix('m') {
                    minutes.trim().parse::<u64>().ok()? * 60
                } else if let Some(secs) = text.strip_suffix('s') {
                    secs.trim().parse::<u64>().ok()?
                } else {
                    text.parse::<u64>().ok()?
                }
            }
            _ => return None,
        };
        Some(if seconds > 300 {
            CacheWriteTtl::OneHour
        } else {
            CacheWriteTtl::FiveMinutes
        })
    }

    pub fn from_request(req: &crate::anthropic::types::MessagesRequest) -> Self {
        fn scan(value: &serde_json::Value, found: &mut RequestCacheTtl) {
            match value {
                serde_json::Value::Array(items) => items.iter().for_each(|item| scan(item, found)),
                serde_json::Value::Object(_) => {
                    *found = found.with_top_level(RequestCacheTtl::ttl_of_holder(value));
                }
                _ => {}
            }
        }

        let mut found = Self(None);
        let marked = req
            .tools
            .iter()
            .flatten()
            .filter_map(|tool| tool.cache_control.as_ref())
            .chain(
                req.system
                    .iter()
                    .flatten()
                    .filter_map(|block| block.cache_control.as_ref()),
            );
        for cache_control in marked {
            found = found.with_top_level(Self::from_cache_control(cache_control));
        }
        for message in &req.messages {
            scan(&message.content, &mut found);
        }
        found
    }
}

impl ShapingInputs for super::ClaudeAdapter {
    fn conversation_id(&self, facts: &RequestFacts, body: &Bytes) -> Option<String> {
        facts.metadata_conversation_id.clone().or_else(|| {
            request_payload(facts, body).and_then(|payload| {
                super::conversation_id::extract_stable_conversation_id(&payload)
            })
        })
    }

    fn conversation_id_from_cache(&self, cache: &(dyn Any + Send + Sync)) -> Option<String> {
        cached_request_payload(cache)
            .and_then(super::conversation_id::extract_stable_conversation_id)
    }

    fn input_tokens_from_cache(&self, cache: &(dyn Any + Send + Sync)) -> i32 {
        cached_request_payload(cache)
            .map(|payload| {
                super::tokens::count_request_tokens(
                    payload.system.as_deref(),
                    &payload.messages,
                    payload.tools.as_deref(),
                ) as i32
            })
            .unwrap_or(0)
    }

    fn input_tokens(&self, facts: &RequestFacts, body: &Bytes) -> i32 {
        request_payload(facts, body)
            .map(|payload| {
                super::tokens::count_request_tokens(
                    payload.system.as_deref(),
                    &payload.messages,
                    payload.tools.as_deref(),
                ) as i32
            })
            .unwrap_or(0)
    }

    fn cache_blocks(&self, body: &Bytes, strategy: CacheBlockStrategy) -> Option<Vec<CacheBlock>> {
        let payload = serde_json::from_slice::<MessagesRequest>(body).ok()?;
        Some(request_cache_blocks(&payload, strategy))
    }

    fn cache_blocks_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        strategy: CacheBlockStrategy,
    ) -> Option<Vec<CacheBlock>> {
        cached_request_payload(cache).map(|payload| request_cache_blocks(payload, strategy))
    }

    fn qualifies_for_cache(&self, body: &Bytes, strict: bool, model: &str) -> bool {
        let Ok(payload) = serde_json::from_slice::<MessagesRequest>(body) else {
            return false;
        };
        let top_level_cache_control =
            serde_json::from_slice::<Value>(body)
                .ok()
                .is_some_and(|value| {
                    value
                        .get("cache_control")
                        .is_some_and(|marker| !marker.is_null())
                });
        request_qualifies_for_prompt_cache(&payload, !strict || top_level_cache_control, model)
    }

    fn qualifies_for_cache_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        strict: bool,
        top_level_marker: bool,
        model: &str,
    ) -> bool {
        cached_request_payload(cache).is_some_and(|payload| {
            request_qualifies_for_prompt_cache(payload, !strict || top_level_marker, model)
        })
    }

    fn min_cacheable_tokens(&self, model: &str) -> i32 {
        min_cacheable_tokens_for_model(model)
    }

    fn request_cache_ttl(&self, body: &Bytes) -> RequestCacheTtl {
        let Ok(payload) = serde_json::from_slice::<MessagesRequest>(body) else {
            return RequestCacheTtl::default();
        };
        let top_level_ttl = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|value| {
                value
                    .get("cache_control")
                    .and_then(RequestCacheTtl::from_cache_control)
            });
        RequestCacheTtl::from_request(&payload).with_top_level(top_level_ttl)
    }

    fn request_cache_ttl_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
        top_level: Option<CacheWriteTtl>,
    ) -> RequestCacheTtl {
        cached_request_payload(cache)
            .map(RequestCacheTtl::from_request)
            .unwrap_or_default()
            .with_top_level(top_level)
    }

    fn suppress_first_turn_fallback_read_from_cache(
        &self,
        cache: &(dyn Any + Send + Sync),
    ) -> bool {
        cached_request_payload(cache)
            .is_some_and(|payload| !has_metadata_conversation_id(payload) && is_first_turn(payload))
    }

    fn canonical_ignored_keys(&self) -> &'static [&'static str] {
        &["cache_control"]
    }
}

#[cfg(test)]
mod shaping_input_tests {
    use super::*;
    use crate::common::contracts::facts::RequestAction;
    use crate::common::contracts::platform::{IngressProtocol, Platform};
    use crate::platform::PlatformAdapter;
    use serde_json::json;

    fn payload(text: &str) -> MessagesRequest {
        serde_json::from_value(json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": text}],
        }))
        .unwrap()
    }

    fn facts(cache: Arc<dyn Any + Send + Sync>) -> RequestFacts {
        RequestFacts {
            ingress: IngressProtocol::AnthropicMessages,
            platform: Platform::Claude,
            action: RequestAction::Generate,
            requested_model: Some("claude-sonnet-4-5".to_string()),
            stream: false,
            max_output_tokens: Some(1024),
            top_level_cache_marker: false,
            metadata_conversation_id: None,
            endpoint_label: "/v1/messages".to_string(),
            platform_cache: cache,
        }
    }

    #[test]
    fn borrowed_request_cache_wins_over_body_and_accepts_both_cache_forms() {
        let adapter = super::super::ClaudeAdapter;
        let cached = payload("cached request text ".repeat(100).as_str());
        let invalid_body = Bytes::from_static(b"not-json");
        let expected = super::super::tokens::count_request_tokens(
            cached.system.as_deref(),
            &cached.messages,
            cached.tools.as_deref(),
        ) as i32;
        for request_facts in [
            facts(Arc::new(cached.clone())),
            facts(Arc::new(Arc::new(cached.clone()))),
        ] {
            assert_eq!(
                adapter.input_tokens(&request_facts, &invalid_body),
                expected
            );
            assert_eq!(
                adapter.input_tokens_from_cache(request_facts.platform_cache.as_ref()),
                expected
            );
            assert_eq!(
                adapter.conversation_id_from_cache(request_facts.platform_cache.as_ref()),
                crate::platform::claude::conversation_id::extract_stable_conversation_id(&cached),
            );
            assert!(!adapter.qualifies_for_cache_from_cache(
                request_facts.platform_cache.as_ref(),
                true,
                false,
                "claude-sonnet-4-5"
            ));
            assert_eq!(
                adapter
                    .request_cache_ttl_from_cache(
                        request_facts.platform_cache.as_ref(),
                        Some(CacheWriteTtl::OneHour)
                    )
                    .0,
                Some(CacheWriteTtl::OneHour),
            );
            assert_eq!(
                adapter.conversation_id(&request_facts, &invalid_body),
                crate::platform::claude::conversation_id::extract_stable_conversation_id(&cached),
            );
            let blocks = adapter
                .cache_blocks_from_cache(
                    request_facts.platform_cache.as_ref(),
                    CacheBlockStrategy::Full,
                )
                .unwrap();
            assert_eq!(blocks.len(), flatten_cache_blocks(&cached).len());
            assert!(adapter.suppress_first_turn_fallback_read_from_cache(
                request_facts.platform_cache.as_ref()
            ));
        }
        assert!(
            adapter
                .cache_blocks(&invalid_body, CacheBlockStrategy::Full)
                .is_none()
        );
        assert!(
            adapter
                .cache_blocks_from_cache(&(), CacheBlockStrategy::Full)
                .is_none()
        );
        assert!(!adapter.suppress_first_turn_fallback_read_from_cache(&()));
        assert_eq!(adapter.input_tokens_from_cache(&()), 0);
        assert_eq!(adapter.conversation_id_from_cache(&()), None);
        assert!(!adapter.qualifies_for_cache_from_cache(&(), false, true, "claude-sonnet-4-5"));
        assert_eq!(
            adapter.request_cache_ttl_from_cache(&(), None),
            RequestCacheTtl::default()
        );
    }

    #[test]
    fn automatic_cache_marker_and_longest_request_ttl_keep_original_meaning() {
        let adapter = super::super::ClaudeAdapter;
        let mut value =
            serde_json::to_value(payload("large prompt ".repeat(1000).as_str())).unwrap();
        let unmarked = Bytes::from(serde_json::to_vec(&value).unwrap());
        assert!(!adapter.qualifies_for_cache(&unmarked, true, "claude-sonnet-4-5"));
        assert!(adapter.qualifies_for_cache(&unmarked, false, "claude-sonnet-4-5"));
        value["cache_control"] = json!({"type": "ephemeral", "ttl": "1h"});
        let automatic = Bytes::from(serde_json::to_vec(&value).unwrap());
        assert!(adapter.qualifies_for_cache(&automatic, true, "claude-sonnet-4-5"));
        let cached = serde_json::from_value::<MessagesRequest>(value).unwrap();
        assert!(adapter.qualifies_for_cache_from_cache(&cached, true, true, "claude-sonnet-4-5"));
        assert!(adapter.qualifies_for_cache_from_cache(&cached, false, false, "claude-sonnet-4-5"));
        assert_eq!(
            adapter.request_cache_ttl(&automatic).0,
            Some(crate::common::contracts::usage::CacheWriteTtl::OneHour),
        );
        let capabilities = adapter.usage_capabilities();
        assert!(capabilities.has_cache_creation);
        assert!(capabilities.has_cache_write_ttl_split);
        assert!(capabilities.requires_explicit_cache_marker);
        assert_eq!(adapter.canonical_ignored_keys(), &["cache_control"]);
    }
}
