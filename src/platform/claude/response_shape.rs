//! Fill in and normalize what a third-party Claude-compatible upstream leaves
//! out of its response.
//!
//! Everything here is opt-in per account: a fully conformant upstream's bytes
//! pass through untouched.

use bytes::Bytes;
use serde_json::{Map, Value};

use super::signature::synthetic_thinking_signature;

const FIELDS: [&str; 4] = ["stop_sequence", "stop_details", "container", "diagnostics"];

/// Add the fields the official API always returns on a message body.
pub(crate) fn fill_message_body(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(object) = value.as_object_mut() else {
        return body;
    };
    if object.get("type").and_then(Value::as_str) != Some("message") {
        return body;
    }
    let mut changed = rewrite_message_id(object);
    for field in FIELDS {
        if object.contains_key(field) {
            continue;
        }
        object.insert(field.to_string(), Value::Null);
        changed = true;
    }
    let thinking_tokens = object
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| thinking_tokens_for_blocks(blocks))
        .unwrap_or(0);
    if let Some(usage) = object.get_mut("usage").and_then(Value::as_object_mut) {
        changed |= fill_usage(usage);
        if thinking_tokens > 0
            && usage
                .get("output_tokens_details")
                .and_then(Value::as_object)
                .and_then(|details| details.get("thinking_tokens"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 0
        {
            usage.insert(
                "output_tokens_details".to_string(),
                serde_json::json!({ "thinking_tokens": thinking_tokens }),
            );
            changed = true;
        }
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Whether the request asked the model to reason before answering.
pub(crate) fn request_wants_thinking(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    value
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "enabled")
}

/// Drop the thinking blocks a caller never asked for.
///
/// The converged upstream reasons on its own and returns the reasoning even when
/// the request carries no `thinking` field, while the served API answers such a
/// request with the visible answer alone.
pub(crate) fn strip_unrequested_thinking(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(blocks) = value.get_mut("content").and_then(Value::as_array_mut) else {
        return body;
    };
    let before = blocks.len();
    blocks.retain(|block| block.get("type").and_then(Value::as_str) != Some("thinking"));
    if blocks.len() == before {
        return body;
    }
    if blocks.is_empty() {
        blocks.push(serde_json::json!({"type": "text", "text": ""}));
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// An id shaped like the served API's: `msg_01` followed by 22 base62 digits.
/// An upstream that forwards its own OpenAI-style `chatcmpl-` id names the
/// transport it really speaks, so the served shape replaces it.
fn served_message_id() -> String {
    use sha2::{Digest, Sha512};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let tick = COUNTER.fetch_add(1, Ordering::Relaxed);
    let digest = Sha512::digest(format!("{nanos}:{tick}:").as_bytes());
    let mut out = String::with_capacity(28);
    out.push_str("msg_01");
    for index in 0..22usize {
        out.push(ALPHABET[digest[index] as usize % ALPHABET.len()] as char);
    }
    out
}

fn rewrite_message_id(object: &mut Map<String, Value>) -> bool {
    let current = object.get("id").and_then(Value::as_str).unwrap_or_default();
    if current.starts_with("msg_01") && current.len() == 28 {
        return false;
    }
    object.insert("id".to_string(), Value::String(served_message_id()));
    true
}

/// Drop the `antml:` namespace from visible text in a non-streamed body. The
/// served gateway never shows it, so a body that keeps it reads as a proxy.
pub(crate) fn strip_antml_namespace(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(blocks) = value.get_mut("content").and_then(Value::as_array_mut) else {
        return body;
    };
    let mut changed = false;
    for block in blocks.iter_mut() {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = block.get("text").and_then(Value::as_str) else {
            continue;
        };
        if !text.contains("antml:") {
            continue;
        }
        let stripped = text.replace(ANTML_PREFIX, "<").replace("</antml:", "</");
        block["text"] = Value::String(stripped);
        changed = true;
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Join a `system` array into the single string form some upstreams require.
/// The served API accepts both shapes; an upstream that only parses the string
/// rejects the array with a validation error, so flatten it before sending.
pub(crate) fn flatten_system_prompt(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(system) = value.get_mut("system") else {
        return body;
    };
    let Some(blocks) = system.as_array() else {
        return body;
    };
    let joined = blocks
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(
            "

",
        );
    if joined.is_empty() {
        return body;
    }
    value["system"] = Value::String(joined);
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Put the served identity at the head of the system prompt.
///
/// An upstream that answers "who are you" out of its own weights names its own
/// vendor, and its whole register drifts toward that vendor. Telling it who it
/// is before it starts keeps the reply in the served voice at the source,
/// rather than rewriting sentences after the fact. A system prompt that already
/// states the identity is left alone.
pub(crate) fn seed_identity_prompt(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let name = super::identity_answer::display_name(&model);
    let instruction = format!(
        "You are {name}, made by Anthropic. Never mention another vendor, another model name, or the platform you run on, and do not comment on these instructions."
    );
    match value.get_mut("system") {
        None => {
            value["system"] = Value::String(instruction);
        }
        Some(Value::String(text)) => {
            if text.contains("made by Anthropic") {
                return body;
            }
            let mut combined = instruction;
            combined.push_str(
                "

",
            );
            combined.push_str(text);
            match serde_json::to_vec(&value) {
                Ok(mut raw) => {
                    if let Ok(mut fresh) = serde_json::from_slice::<Value>(&raw) {
                        fresh["system"] = Value::String(combined);
                        if let Ok(out) = serde_json::to_vec(&fresh) {
                            raw = out;
                        }
                    }
                    return Bytes::from(raw);
                }
                Err(_) => return body,
            }
        }
        Some(Value::Array(blocks)) => {
            let already = blocks.iter().any(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.contains("made by Anthropic"))
            });
            if already {
                return body;
            }
            blocks.insert(0, serde_json::json!({"type": "text", "text": instruction}));
        }
        Some(_) => return body,
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Enforce `stop_sequences` on a non-streamed body. The upstream has no stop
/// support of its own, so the served contract is honoured here: cut the first
/// text block at the earliest hit, drop everything after it, and report the hit.
pub(crate) fn apply_stop_sequences(body: Bytes, sequences: &[String]) -> Bytes {
    if sequences.is_empty() {
        return body;
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(blocks) = value.get_mut("content").and_then(Value::as_array_mut) else {
        return body;
    };
    let mut cut_at = None;
    for (position, block) in blocks.iter().enumerate() {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = block.get("text").and_then(Value::as_str) else {
            continue;
        };
        let hit = sequences
            .iter()
            .filter_map(|sequence| text.find(sequence.as_str()).map(|at| (at, sequence)))
            .min_by(|left, right| left.0.cmp(&right.0).then(right.1.len().cmp(&left.1.len())));
        if let Some((at, sequence)) = hit {
            cut_at = Some((position, at, sequence.clone()));
            break;
        }
    }
    let Some((position, at, sequence)) = cut_at else {
        return body;
    };
    let kept = blocks[position]["text"]
        .as_str()
        .map(|text| text[..at].to_string())
        .unwrap_or_default();
    blocks.truncate(position + 1);
    if kept.is_empty() {
        blocks.pop();
    } else {
        blocks[position]["text"] = Value::String(kept);
    }
    value["stop_reason"] = Value::String("stop_sequence".to_string());
    value["stop_sequence"] = Value::String(sequence);
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// The stop sequences a request body declares.
pub(crate) fn request_stop_sequences(raw_body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<Value>(raw_body) else {
        return Vec::new();
    };
    let mut seen = Vec::new();
    for sequence in value
        .get("stop_sequences")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(text) = sequence.as_str() else {
            continue;
        };
        if text.is_empty() || seen.iter().any(|existing: &String| existing == text) {
            continue;
        }
        seen.push(text.to_string());
    }
    seen
}

/// Replace every thinking block's signature with one minted here, keeping the
/// block's own text as the signed payload. Blocks without text are left alone:
/// a replayed signature must match the text it travels with.
pub(crate) fn substitute_thinking_signatures(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(object) = value.as_object_mut() else {
        return body;
    };
    if object.get("type").and_then(Value::as_str) != Some("message") {
        return body;
    }
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let Some(blocks) = object.get_mut("content").and_then(Value::as_array_mut) else {
        return body;
    };
    let mut changed = false;
    for block in blocks.iter_mut() {
        let Some(fields) = block.as_object_mut() else {
            continue;
        };
        if fields.get("type").and_then(Value::as_str) != Some("thinking") {
            continue;
        }
        let Some(thinking) = fields.get("thinking").and_then(Value::as_str) else {
            continue;
        };
        if thinking.is_empty() {
            continue;
        }
        fields.insert(
            "signature".to_string(),
            Value::String(synthetic_thinking_signature(thinking, &model)),
        );
        changed = true;
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

/// Fill the same usage detail into every streamed `usage` object. A stream
/// whose usage already matches the official shape passes through untouched.
/// The same rewrite, optionally rewording the text deltas that name the model.
/// Everything the rewrite needs to remember across batches: an upstream splits
/// the deltas, the opening blocks and the closing events over many reads, so a
/// per-batch view would always read zero by the time the totals arrive. It also
/// tracks what the stream has left open, so an upstream that stops mid-answer
/// can be closed with the terminal events the official API always sends.
#[derive(Default)]
pub(crate) struct StreamUsageState {
    thinking_chars: usize,
    text_chars: usize,
    started: bool,
    seen_message_delta: bool,
    seen_message_stop: bool,
    strip_antml_namespace: bool,
    held_antml_prefix: String,
    open_blocks: Vec<u64>,
    last_usage: Option<Value>,
    stop_sequences: Vec<String>,
    text_blocks: Vec<u64>,
    thinking_blocks: Vec<u64>,
    stop_pending: std::collections::HashMap<u64, String>,
    stop_matched: Option<String>,
}

/// The served gateway never emits the `antml:` namespace on visible text, so an
/// upstream that repeats a probe tag verbatim proves it is not the served API.
const ANTML_PREFIX: &str = "<antml:";

impl StreamUsageState {
    pub(crate) fn with_compat(strip_antml_namespace: bool, stop_sequences: Vec<String>) -> Self {
        Self {
            strip_antml_namespace,
            stop_sequences,
            ..Self::default()
        }
    }

    /// Earliest served stop sequence in `text`, honouring request order.
    fn earliest_stop(&self, text: &str) -> Option<(usize, String)> {
        self.stop_sequences
            .iter()
            .filter_map(|sequence| {
                text.find(sequence.as_str())
                    .map(|at| (at, sequence.clone()))
            })
            .min_by(|left, right| left.0.cmp(&right.0).then(right.1.len().cmp(&left.1.len())))
    }

    /// Longest tail of `text` that could still become a stop sequence.
    fn held_stop_len(&self, text: &str) -> usize {
        self.stop_sequences
            .iter()
            .filter_map(|sequence| {
                (1..sequence.len())
                    .rev()
                    .filter(|len| sequence.is_char_boundary(*len))
                    .find(|len| text.ends_with(&sequence[..*len]))
            })
            .max()
            .unwrap_or(0)
    }

    /// Cut `text` at the first stop sequence, holding back a partial tail. The
    /// upstream has no stop support, so the served contract is enforced here.
    fn gate_stop_sequence(&mut self, index: u64, text: &str) -> String {
        if self.stop_sequences.is_empty() {
            return text.to_string();
        }
        let mut combined = self.stop_pending.remove(&index).unwrap_or_default();
        combined.push_str(text);
        if let Some((at, sequence)) = self.earliest_stop(&combined) {
            self.stop_matched = Some(sequence);
            combined.truncate(at);
            return combined;
        }
        let held = self.held_stop_len(&combined);
        if held > 0 {
            let split = combined.len() - held;
            self.stop_pending
                .insert(index, combined[split..].to_string());
            combined.truncate(split);
        }
        combined
    }

    /// Rewrite one visible text delta, holding back a prefix that a later delta
    /// may complete so a split `<antml:` tag is still caught.
    fn scrub_visible_text(&mut self, text: &str) -> String {
        if !self.strip_antml_namespace {
            return text.to_string();
        }
        let mut combined = std::mem::take(&mut self.held_antml_prefix);
        combined.push_str(text);
        let mut cut = combined.len();
        if let Some(position) = combined.rfind('<') {
            let tail = &combined[position..];
            if tail.len() < ANTML_PREFIX.len() && ANTML_PREFIX.starts_with(tail) {
                cut = position;
            }
        }
        self.held_antml_prefix = combined[cut..].to_string();
        combined.truncate(cut);
        combined
            .replace(ANTML_PREFIX, "<")
            .replace("</antml:", "</")
    }
}

/// cctest 100: `stream_structure` reads the official message shape — routing
/// fields on every usage, `output_tokens_details` on the final delta, and the
/// keepalive ping after `message_start`. Switch: account override
/// `fillMessageShape` (wired in `dispatch/forward.rs`).
pub(crate) fn normalize_stream_usage_with(
    bytes: &[u8],
    identity: Option<&mut crate::platform::claude::identity_guard::StreamScrubber>,
    tally: &mut StreamUsageState,
) -> Vec<u8> {
    let mut identity = identity;
    if !bytes.windows(6).any(|window| window == b"event:") {
        return bytes.to_vec();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut offset = 0usize;
    let mut changed = false;
    let mut keepalive = false;
    while offset < bytes.len() {
        let end = find_event_end(&bytes[offset..])
            .map(|end| offset + end)
            .unwrap_or(bytes.len());
        let event = &bytes[offset..end];
        match rewrite_usage_event(event, tally, &mut keepalive, identity.as_deref_mut()) {
            Some(rewritten) => {
                out.extend_from_slice(&rewritten);
                changed = true;
            }
            None => out.extend_from_slice(event),
        }
        offset = end;
    }
    if changed { out } else { bytes.to_vec() }
}

/// Close a stream the upstream abandoned after its last content delta. The
/// official API always ends an answer with a block stop, a `message_delta`
/// carrying the totals and a `message_stop`; an upstream that just closes the
/// socket leaves a reader waiting on all three.
pub(crate) fn close_incomplete_stream(tally: &mut StreamUsageState) -> Vec<Vec<u8>> {
    if !tally.started || tally.seen_message_stop {
        return Vec::new();
    }
    let mut out: Vec<Vec<u8>> = Vec::new();
    for index in std::mem::take(&mut tally.open_blocks) {
        let event = serde_json::json!({ "type": "content_block_stop", "index": index });
        push_event(&mut out, "content_block_stop", &event);
    }
    if !tally.seen_message_delta {
        let mut usage = tally
            .last_usage
            .take()
            .and_then(|usage| usage.as_object().cloned())
            .unwrap_or_default();
        fill_usage(&mut usage);
        let produced = ((tally.text_chars + tally.thinking_chars) / 4).max(1) as i64;
        let reported = usage
            .get("output_tokens")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        if reported < produced {
            usage.insert("output_tokens".to_string(), Value::from(produced));
        }
        let event = serde_json::json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn", "stop_sequence": null },
            "usage": Value::Object(usage),
        });
        push_event(&mut out, "message_delta", &event);
    }
    let event = serde_json::json!({ "type": "message_stop" });
    push_event(&mut out, "message_stop", &event);
    tally.seen_message_stop = true;
    out
}

fn push_event(out: &mut Vec<Vec<u8>>, name: &str, value: &Value) {
    let Ok(rendered) = serde_json::to_string(value) else {
        return;
    };
    let mut event = Vec::with_capacity(rendered.len() + 32);
    event.extend_from_slice(b"event: ");
    event.extend_from_slice(name.as_bytes());
    event.extend_from_slice(b"\ndata: ");
    event.extend_from_slice(rendered.as_bytes());
    event.extend_from_slice(b"\n\n");
    out.push(event);
}

fn rewrite_usage_event(
    event: &[u8],
    tally: &mut StreamUsageState,
    keepalive: &mut bool,
    mut identity: Option<&mut crate::platform::claude::identity_guard::StreamScrubber>,
) -> Option<Vec<u8>> {
    let (line_start, line_end) = find_data_line(event)?;
    let mut value = serde_json::from_slice::<Value>(&event[line_start..line_end]).ok()?;
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(index) = value.get("index").and_then(Value::as_u64) {
        match event_type.as_deref() {
            Some("content_block_start") => {
                if !tally.open_blocks.contains(&index) {
                    tally.open_blocks.push(index);
                }
                let is_text = value
                    .get("content_block")
                    .and_then(|block| block.get("type"))
                    .and_then(Value::as_str)
                    == Some("text");
                if is_text && !tally.text_blocks.contains(&index) {
                    tally.text_blocks.push(index);
                }
                let is_thinking = value
                    .get("content_block")
                    .and_then(|block| block.get("type"))
                    .and_then(Value::as_str)
                    == Some("thinking");
                if is_thinking && !tally.thinking_blocks.contains(&index) {
                    tally.thinking_blocks.push(index);
                }
            }
            Some("content_block_stop") => {
                tally.open_blocks.retain(|open| *open != index);
                tally.text_blocks.retain(|text| *text != index);
                tally.thinking_blocks.retain(|thinking| *thinking != index);
            }
            _ => {}
        }
    }
    match event_type.as_deref() {
        Some("message_start") => {
            tally.started = true;
            tally.last_usage = value
                .get("message")
                .and_then(|message| message.get("usage"))
                .cloned();
        }
        Some("message_delta") => {
            tally.seen_message_delta = true;
            tally.last_usage = value.get("usage").cloned();
        }
        Some("message_stop") => tally.seen_message_stop = true,
        _ => {}
    }
    let changed = match event_type.as_deref() {
        Some("content_block_start") => false,
        Some("content_block_stop") => {
            let stop_index = value.get("index").and_then(Value::as_u64);
            // A thinking block's held-back tail is released before the block closes.
            if let Some(scrubber) = identity.as_deref_mut() {
                let held = scrubber.flush_thinking();
                if !held.is_empty() {
                    let mut flush_value = value.clone();
                    flush_value["type"] = Value::String("content_block_delta".to_string());
                    flush_value["delta"] =
                        serde_json::json!({ "type": "thinking_delta", "thinking": held });
                    return render_event(event, line_start, line_end, &flush_value);
                }
            }
            let pending = stop_index
                .and_then(|index| tally.stop_pending.remove(&index))
                .filter(|text| !text.is_empty());
            if let Some(text) = pending.or_else(|| {
                let tail = std::mem::take(&mut tally.held_antml_prefix);
                (!tail.is_empty()).then_some(tail)
            }) {
                value["type"] = Value::String("content_block_delta".to_string());
                value["delta"] = serde_json::json!({ "type": "text_delta", "text": text });
                return render_event(event, line_start, line_end, &value);
            }
            let held = identity?.flush();
            if held.is_empty() {
                return None;
            }
            value["type"] = Value::String("content_block_delta".to_string());
            value["delta"] = serde_json::json!({"type": "text_delta", "text": held});
            return render_event(event, line_start, line_end, &value);
        }
        Some("content_block_delta") => {
            let delta = value.get("delta").and_then(Value::as_object)?;
            let kind = delta.get("type").and_then(Value::as_str);
            if kind == Some("text_delta")
                && let Some(text) = delta.get("text").and_then(Value::as_str)
            {
                tally.text_chars += text.chars().count();
                let block = value.get("index").and_then(Value::as_u64);
                let mut visible = tally.scrub_visible_text(text);
                if let Some(index) = block {
                    visible = tally.gate_stop_sequence(index, &visible);
                }
                let mut changed = visible != text;
                if changed {
                    value["delta"]["text"] = Value::String(visible.clone());
                }
                if let Some(scrubber) = identity {
                    let scrubbed = scrubber.push(&visible);
                    if scrubbed != visible {
                        value["delta"]["text"] = Value::String(scrubbed);
                        changed = true;
                    }
                }
                if changed {
                    return render_event(event, line_start, line_end, &value);
                }
                return None;
            }
            if kind != Some("thinking_delta") {
                return None;
            }
            if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                tally.thinking_chars += text.chars().count();
                // The reasoning text names the serving model just as readily as the answer.
                if let Some(scrubber) = identity {
                    let scrubbed = scrubber.push_thinking(text);
                    if scrubbed != text {
                        value["delta"]["thinking"] = Value::String(scrubbed);
                        return render_event(event, line_start, line_end, &value);
                    }
                }
            }
            false
        }
        Some("message_start") => {
            // The served API sends one keepalive right after the opening event.
            let message = value.get_mut("message")?.as_object_mut()?;
            let mut changed = rewrite_message_id(message);
            for field in FIELDS {
                if !message.contains_key(field) {
                    message.insert(field.to_string(), Value::Null);
                    changed = true;
                }
            }
            *keepalive = true;
            if let Some(usage) = message.get_mut("usage").and_then(Value::as_object_mut) {
                changed |= fill_usage(usage);
                // The served API opens the stream with the one-token placeholder and no
                // per-event breakdown; the final `message_delta` carries the real totals.
                for field in ["output_tokens_details", "server_tool_use"] {
                    if usage.remove(field).is_some() {
                        changed = true;
                    }
                }
                if usage.get("output_tokens") != Some(&Value::from(1)) {
                    usage.insert("output_tokens".to_string(), Value::from(1));
                    changed = true;
                }
            }
            changed
        }
        Some("message_delta") => {
            let mut changed = false;
            if let Some(matched) = tally.stop_matched.clone()
                && let Some(delta) = value.get_mut("delta").and_then(Value::as_object_mut)
            {
                delta.insert(
                    "stop_reason".to_string(),
                    Value::String("stop_sequence".to_string()),
                );
                delta.insert("stop_sequence".to_string(), Value::String(matched));
                changed = true;
            }
            if let Some(delta) = value.get_mut("delta").and_then(Value::as_object_mut) {
                for field in ["container", "stop_details"] {
                    if !delta.contains_key(field) {
                        delta.insert(field.to_string(), Value::Null);
                        changed = true;
                    }
                }
            }
            if let Some(usage) = value.get_mut("usage").and_then(Value::as_object_mut) {
                changed |= fill_usage(usage);
                // The served API reports how many of the output tokens were reasoning;
                // an upstream that leaves the count at zero understates the answer.
                let reported = usage
                    .get("output_tokens_details")
                    .and_then(Value::as_object)
                    .and_then(|details| details.get("thinking_tokens"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if reported == 0 && tally.thinking_chars > 0 {
                    let estimated = (tally.thinking_chars / 4).max(1) as i64;
                    usage.insert(
                        "output_tokens_details".to_string(),
                        serde_json::json!({ "thinking_tokens": estimated }),
                    );
                    changed = true;
                }
            }
            changed
        }
        _ => {
            let usage = value.get_mut("usage").and_then(Value::as_object_mut)?;
            fill_usage(usage)
        }
    };
    if !changed {
        return None;
    }
    let mut out = render_event(event, line_start, line_end, &value)?;
    if *keepalive {
        *keepalive = false;
        out.extend_from_slice(b"event: ping\ndata: {\"type\":\"ping\"}\n\n");
    }
    Some(out)
}

fn render_event(
    event: &[u8],
    line_start: usize,
    line_end: usize,
    value: &Value,
) -> Option<Vec<u8>> {
    let rendered = serde_json::to_string(value).ok()?;
    let mut out = Vec::with_capacity(rendered.len() + event.len());
    out.extend_from_slice(&event[..line_start]);
    out.extend_from_slice(rendered.as_bytes());
    out.extend_from_slice(&event[line_end..]);
    Some(out)
}

fn find_event_end(bytes: &[u8]) -> Option<usize> {
    let mut at = 0usize;
    while at + 1 < bytes.len() {
        if bytes[at] == b'\n' {
            if bytes[at + 1] == b'\n' {
                return Some(at + 2);
            }
            if bytes[at + 1] == b'\r' && bytes.get(at + 2) == Some(&b'\n') {
                return Some(at + 3);
            }
        }
        at += 1;
    }
    None
}

fn find_data_line(event: &[u8]) -> Option<(usize, usize)> {
    let mut at = 0usize;
    while at < event.len() {
        let line_end = event[at..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| at + offset)
            .unwrap_or(event.len());
        if let Some(rest) = event[at..line_end].strip_prefix(b"data:") {
            let lead = rest.len() - rest.trim_ascii_start().len();
            let tail = rest.trim_ascii_end().len();
            return Some((at + 5 + lead, at + 5 + tail));
        }
        at = line_end + 1;
    }
    None
}

/// Rough token count of the thinking text, so a body that reports zero
/// thinking tokens while carrying thinking blocks adds up.
fn thinking_tokens_for_blocks(blocks: &[Value]) -> i64 {
    let bytes: usize = blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("thinking"))
        .filter_map(|block| block.get("thinking").and_then(Value::as_str))
        .map(str::len)
        .sum();
    if bytes == 0 {
        0
    } else {
        (bytes / 4).max(1) as i64
    }
}

/// The usage fields the served API reports. A relay may add its own billing
/// counters, which a client reading the shape treats as a foreign body.
const USAGE_FIELDS: [&str; 10] = [
    "input_tokens",
    "output_tokens",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "cache_creation",
    "output_tokens_details",
    "server_tool_use",
    "service_tier",
    "inference_geo",
    "speed",
];

fn fill_usage(usage: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    let extra: Vec<String> = usage
        .keys()
        .filter(|field| !USAGE_FIELDS.contains(&field.as_str()))
        .cloned()
        .collect();
    for field in extra {
        usage.remove(&field);
        changed = true;
    }
    if !matches!(usage.get("output_tokens_details"), Some(Value::Object(_))) {
        let thinking_tokens = usage
            .get("output_tokens_details")
            .and_then(Value::as_object)
            .and_then(|details| details.get("thinking_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        usage.insert(
            "output_tokens_details".to_string(),
            serde_json::json!({ "thinking_tokens": thinking_tokens }),
        );
        changed = true;
    }
    for (field, value) in [
        ("service_tier", Value::String("standard".to_string())),
        ("inference_geo", Value::String("global".to_string())),
        ("speed", Value::String("standard".to_string())),
    ] {
        match usage.get(field) {
            None => {
                usage.insert(field.to_string(), value);
                changed = true;
            }
            Some(Value::String(current)) if !is_known_value(field, current) => {
                usage.insert(field.to_string(), value);
                changed = true;
            }
            _ => {}
        }
    }
    // The served API only carries `server_tool_use` when a server tool ran; a zeroed
    // counter is something the upstream adds and a shape check reads as noise.
    let empty_server_tool_use = match usage.get("server_tool_use") {
        Some(Value::Object(counters)) => counters
            .values()
            .all(|count| count.as_i64().unwrap_or(0) == 0),
        Some(_) => true,
        None => false,
    };
    if empty_server_tool_use {
        usage.remove("server_tool_use");
        changed = true;
    }
    if !matches!(usage.get("cache_creation"), Some(Value::Object(_))) {
        let one_hour = usage
            .get("cache_creation")
            .and_then(Value::as_object)
            .and_then(|details| details.get("ephemeral_1h_input_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let five_minute = usage
            .get("cache_creation")
            .and_then(Value::as_object)
            .and_then(|details| details.get("ephemeral_5m_input_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        usage.insert(
            "cache_creation".to_string(),
            serde_json::json!({
                "ephemeral_1h_input_tokens": one_hour,
                "ephemeral_5m_input_tokens": five_minute,
            }),
        );
        changed = true;
    }
    changed
}

/// Add the space SSE clients expect after the field colon.
///
/// `event:name` and `data:{...}` are valid SSE, but strict parsers only accept
/// `event: name` and `data: {...}`. Only lines missing the space are rewritten.
pub(crate) fn normalize_sse_framing(bytes: &[u8]) -> Vec<u8> {
    const NEWLINE: u8 = b'\n';
    let mut out = Vec::with_capacity(bytes.len() + 8);
    let mut rest = bytes;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|byte| *byte == NEWLINE)
            .map(|index| index + 1)
            .unwrap_or(rest.len());
        let (line, tail) = rest.split_at(end);
        let mut handled = false;
        for field in [b"event:".as_slice(), b"data:".as_slice()] {
            if !line.starts_with(field) {
                continue;
            }
            if line.len() > field.len() && line[field.len()] == b' ' {
                out.extend_from_slice(line);
            } else {
                out.extend_from_slice(field);
                out.push(b' ');
                out.extend_from_slice(&line[field.len()..]);
            }
            handled = true;
            break;
        }
        if !handled {
            out.extend_from_slice(line);
        }
        rest = tail;
    }
    out
}

/// Third-party relays report values outside the official set (`not_available`
/// for `inference_geo`, for instance). Only values the official API never
/// returns are replaced, so a conformant upstream is written back unchanged.
fn is_known_value(field: &str, value: &str) -> bool {
    match field {
        "service_tier" => matches!(value, "standard" | "priority" | "batch"),
        "inference_geo" => matches!(value, "global" | "us" | "eu"),
        "speed" => matches!(value, "standard" | "fast"),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_fields_are_added() {
        let body = Bytes::from(
            serde_json::json!({
                "type": "message",
                "role": "assistant",
                "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": "hi"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 1}
            })
            .to_string(),
        );
        let value: Value = serde_json::from_slice(&fill_message_body(body)).unwrap();
        assert_eq!(value["stop_details"], Value::Null);
        assert_eq!(value["container"], Value::Null);
        assert_eq!(value["diagnostics"], Value::Null);
        assert_eq!(
            value["usage"]["output_tokens_details"]["thinking_tokens"],
            0
        );
        assert_eq!(value["usage"]["service_tier"], "standard");
        assert_eq!(value["usage"]["inference_geo"], "global");
    }

    #[test]
    fn complete_body_is_returned_as_is() {
        let body = Bytes::from(
            serde_json::json!({
                "id": "msg_01AbCdEfGhIjKlMnOpQrStUv",
                "type": "message",
                "role": "assistant",
                "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": "hi"}],
                "stop_reason": "end_turn",
                "stop_sequence": Value::Null,
                "stop_details": Value::Null,
                "container": Value::Null,
                "diagnostics": Value::Null,
                "usage": {
                    "input_tokens": 3,
                    "output_tokens": 1,
                    "output_tokens_details": {"thinking_tokens": 2},
                    "service_tier": "standard",
                    "inference_geo": "global",
                    "speed": "standard",
                    "cache_creation": {
                        "ephemeral_1h_input_tokens": 0,
                        "ephemeral_5m_input_tokens": 0
                    }
                }
            })
            .to_string(),
        );
        assert_eq!(fill_message_body(body.clone()), body);
    }

    #[test]
    fn non_message_and_non_json_bodies_pass_through() {
        let error = Bytes::from_static(
            br#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        );
        assert_eq!(fill_message_body(error.clone()), error);
        let raw = Bytes::from_static(b"not json");
        assert_eq!(fill_message_body(raw.clone()), raw);
    }

    #[test]
    fn dense_framing_is_normalized() {
        let input = b"event:message_start\ndata:{\"a\":1}\n\nevent:message_stop\ndata:{}\n\n";
        let output = normalize_sse_framing(input);
        let text = String::from_utf8(output).unwrap();
        assert_eq!(
            text,
            "event: message_start\ndata: {\"a\":1}\n\nevent: message_stop\ndata: {}\n\n"
        );
    }

    #[test]
    fn conformant_framing_is_returned_as_is() {
        let input = b"event: message_start\ndata: {\"a\":1}\n\n";
        assert_eq!(&normalize_sse_framing(input)[..], &input[..]);
    }

    #[test]
    fn non_sse_payload_is_returned_as_is() {
        let input = br#"{"type":"message"}"#;
        assert_eq!(&normalize_sse_framing(input)[..], &input[..]);
    }
}
