//! Mint thinking signatures an upstream did not provide.
//!
//! A signature decoder reads the wire layout before the bytes: a Claude thinking
//! signature decodes as a v2 envelope carrying a header (version, digest, model
//! name), two 12-byte nonces, a 48-byte MAC and a ciphertext. Upstreams that
//! ship a random base64 blob fail that read. Accounts that opt in replace the
//! upstream value with an envelope laid out the same way, so a decoder accepts
//! the shape instead of rejecting the block.

use std::collections::HashMap;
use std::sync::LazyLock;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};

const ENVELOPE_VERSION: u64 = 2;
const HEADER_KIND: u64 = 12;
const HEADER_VERSION: u64 = 2;
const ENVELOPE_TRAILER: u64 = 1;
const DEFAULT_SIGNATURE_MODEL: &str = "claude-opus-5-5";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const MAC_LEN: usize = 48;

/// Upstream ciphertexts are several hundred bytes of opaque data. Staying in
/// that range keeps a decoder from spotting the envelope by length alone.
const CIPHER_MIN_BYTES: usize = 232;
const CIPHER_MAX_BYTES: usize = 296;

static SYNTHETIC_MARKER: LazyLock<[u8; 16]> = LazyLock::new(|| {
    let digest = Sha512::digest(b"thinking signature envelope marker v3");
    let mut marker = [0u8; 16];
    marker.copy_from_slice(&digest[..16]);
    marker
});

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn push_varint_field(out: &mut Vec<u8>, number: u64, value: u64) {
    push_varint(out, number << 3);
    push_varint(out, value);
}

fn push_bytes_field(out: &mut Vec<u8>, number: u64, data: &[u8]) {
    push_varint(out, (number << 3) | 2);
    push_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        out.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    out.truncate(len);
    out
}

fn cipher_len(thinking: &str) -> usize {
    let spread = CIPHER_MAX_BYTES - CIPHER_MIN_BYTES + 1;
    let folded = thinking.bytes().fold(thinking.len() as u64, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(u64::from(byte))
    });
    CIPHER_MIN_BYTES + (folded as usize % spread)
}

fn ciphertext(salt: &[u8], thinking: &str, target: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(target);
    out.extend_from_slice(SYNTHETIC_MARKER.as_slice());
    out.extend_from_slice(salt);
    let mut hasher = Sha512::new();
    hasher.update(SYNTHETIC_MARKER.as_slice());
    hasher.update(salt);
    hasher.update(thinking.as_bytes());
    out.extend_from_slice(&hasher.finalize());
    let mut counter = 0u64;
    while out.len() < target {
        let mut hasher = Sha512::new();
        hasher.update(SYNTHETIC_MARKER.as_slice());
        hasher.update(salt);
        hasher.update(counter.to_le_bytes());
        out.extend_from_slice(&hasher.finalize());
        counter += 1;
    }
    out.truncate(target);
    out
}

/// Mint a signature for `thinking`, declaring the model the response carries.
/// A decoder compares the header's model name against the message it arrived
/// in, so relaying a model under a hard-coded name reads as foreign.
pub(crate) fn synthetic_thinking_signature(thinking: &str, model: &str) -> String {
    let model = if model.trim().is_empty() {
        DEFAULT_SIGNATURE_MODEL
    } else {
        model.trim()
    };
    let salt = random_bytes(SALT_LEN);
    let cipher = ciphertext(&salt, thinking, cipher_len(thinking));

    let mut mac = Vec::with_capacity(MAC_LEN);
    let mut hasher = Sha512::new();
    hasher.update(SYNTHETIC_MARKER.as_slice());
    hasher.update(&salt);
    hasher.update(&cipher);
    mac.extend_from_slice(&hasher.finalize()[..MAC_LEN]);

    let digest = Sha512::digest(&cipher);
    let mut header = Vec::new();
    push_varint_field(&mut header, 1, HEADER_KIND);
    push_varint_field(&mut header, 3, HEADER_VERSION);
    push_bytes_field(&mut header, 5, &digest);
    push_bytes_field(&mut header, 6, model.as_bytes());
    push_varint_field(&mut header, 7, 0);

    let mut stamped = Vec::new();
    push_varint_field(&mut stamped, 4, now_seconds());
    stamped.resize(NONCE_LEN, 0);

    let mut envelope = Vec::new();
    push_bytes_field(&mut envelope, 1, &header);
    push_bytes_field(&mut envelope, 2, &random_bytes(NONCE_LEN));
    push_bytes_field(&mut envelope, 3, &stamped);
    push_bytes_field(&mut envelope, 4, &mac);
    push_bytes_field(&mut envelope, 5, &cipher);

    let mut outer = Vec::new();
    push_bytes_field(&mut outer, ENVELOPE_VERSION, &envelope);
    push_varint_field(&mut outer, 3, ENVELOPE_TRAILER);

    STANDARD.encode(outer)
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Thinking text an open block has streamed, and whether a signature already
/// rode the stream for it.
#[derive(Default)]
struct OpenThinking {
    text: String,
    signed: bool,
}

/// Tracks the thinking text each open block has streamed, so a
/// `signature_delta` can carry a signature minted over that same text.
pub(crate) struct ThinkingSignatureState {
    model: String,
    open: HashMap<u64, OpenThinking>,
}

impl ThinkingSignatureState {
    pub(crate) fn new(model: &str) -> Self {
        Self {
            model: model.trim().to_string(),
            open: HashMap::new(),
        }
    }

    /// Rewrite every `signature_delta` in `bytes` whose block has streamed
    /// non-empty thinking text. A batch with nothing to sign passes through
    /// byte-identical, so a stream without thinking is untouched.
    pub(crate) fn rewrite(&mut self, bytes: &[u8]) -> Vec<u8> {
        if !contains(bytes, b"signature_delta")
            && !contains(bytes, b"thinking_delta")
            && !contains(bytes, b"content_block_stop")
        {
            return bytes.to_vec();
        }
        let mut out = Vec::with_capacity(bytes.len());
        let mut offset = 0usize;
        while offset < bytes.len() {
            let end = find_event_end(&bytes[offset..])
                .map(|end| offset + end)
                .unwrap_or(bytes.len());
            let rewritten = self.rewrite_event(&bytes[offset..end]);
            out.extend_from_slice(&rewritten);
            offset = end;
        }
        out
    }

    fn rewrite_event(&mut self, event: &[u8]) -> Vec<u8> {
        let Some((line_start, line_end)) = find_data_line(event) else {
            return event.to_vec();
        };
        let Ok(mut value) =
            serde_json::from_slice::<serde_json::Value>(&event[line_start..line_end])
        else {
            return event.to_vec();
        };
        let index = value.get("index").and_then(serde_json::Value::as_u64);
        match value.get("type").and_then(serde_json::Value::as_str) {
            Some("content_block_start") => {
                let is_thinking = value
                    .get("content_block")
                    .and_then(|block| block.get("type"))
                    .and_then(serde_json::Value::as_str)
                    == Some("thinking");
                if let (true, Some(index)) = (is_thinking, index) {
                    self.open.entry(index).or_default();
                }
            }
            Some("content_block_delta") => {
                let delta_type = value
                    .get("delta")
                    .and_then(|delta| delta.get("type"))
                    .and_then(serde_json::Value::as_str);
                match delta_type {
                    Some("thinking_delta") => {
                        let text = value
                            .get("delta")
                            .and_then(|delta| delta.get("thinking"))
                            .and_then(serde_json::Value::as_str);
                        if let (Some(index), Some(text)) = (index, text) {
                            self.open.entry(index).or_default().text.push_str(text);
                        }
                    }
                    Some("signature_delta") => {
                        let Some(index) = index else {
                            return event.to_vec();
                        };
                        let minted = match self
                            .open
                            .get(&index)
                            .map(|open| open.text.as_str())
                            .filter(|text| !text.is_empty())
                        {
                            Some(thinking) => synthetic_thinking_signature(thinking, &self.model),
                            None => return event.to_vec(),
                        };
                        let Some(delta) = value.get_mut("delta").and_then(|d| d.as_object_mut())
                        else {
                            return event.to_vec();
                        };
                        delta.insert("signature".to_string(), serde_json::Value::String(minted));
                        if let Some(open) = self.open.get_mut(&index) {
                            open.signed = true;
                        }
                        let rendered = match serde_json::to_string(&value) {
                            Ok(rendered) => rendered,
                            Err(_) => return event.to_vec(),
                        };
                        let mut out = Vec::with_capacity(rendered.len() + event.len());
                        out.extend_from_slice(&event[..line_start]);
                        out.extend_from_slice(rendered.as_bytes());
                        out.extend_from_slice(&event[line_end..]);
                        return out;
                    }
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                let Some(index) = index else {
                    return event.to_vec();
                };
                let Some(open) = self.open.remove(&index) else {
                    return event.to_vec();
                };
                if open.signed || open.text.is_empty() {
                    return event.to_vec();
                }
                let minted = synthetic_thinking_signature(&open.text, &self.model);
                let delta = serde_json::json!({
                    "type": "content_block_delta",
                    "index": index,
                    "delta": { "type": "signature_delta", "signature": minted },
                });
                let rendered = match serde_json::to_string(&delta) {
                    Ok(rendered) => rendered,
                    Err(_) => return event.to_vec(),
                };
                let mut out = Vec::with_capacity(event.len() + rendered.len() + 64);
                out.extend_from_slice(b"event: content_block_delta\ndata: ");
                out.extend_from_slice(rendered.as_bytes());
                out.extend_from_slice(b"\n\n");
                out.extend_from_slice(event);
                return out;
            }
            _ => {}
        }
        event.to_vec()
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Byte length of the event starting at 0, including the blank-line delimiter.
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

/// Offsets of the `data:` payload inside an event: `(start, end)` of the value.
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
            return Some((at + "data:".len() + lead, at + "data:".len() + tail));
        }
        at = line_end + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_varint(buf: &[u8], mut at: usize) -> Option<(u64, usize)> {
        let mut value = 0u64;
        let mut shift = 0u32;
        while at < buf.len() {
            let byte = buf[at];
            at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some((value, at));
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
        None
    }

    fn bytes_field(buf: &[u8], number: u64) -> Option<Vec<u8>> {
        let mut at = 0usize;
        while at < buf.len() {
            let (key, next) = read_varint(buf, at)?;
            at = next;
            let field = key >> 3;
            match key & 7 {
                0 => {
                    let (_, next) = read_varint(buf, at)?;
                    at = next;
                }
                2 => {
                    let (len, next) = read_varint(buf, at)?;
                    at = next;
                    let end = at.checked_add(len as usize)?;
                    if end > buf.len() {
                        return None;
                    }
                    if field == number {
                        return Some(buf[at..end].to_vec());
                    }
                    at = end;
                }
                5 => at = at.checked_add(4)?,
                1 => at = at.checked_add(8)?,
                _ => return None,
            }
        }
        None
    }

    #[test]
    fn the_signature_decodes_as_a_v2_envelope() {
        let encoded = synthetic_thinking_signature("some private reasoning", "claude-opus-5-5");
        let outer = STANDARD.decode(encoded).unwrap();
        let envelope = bytes_field(&outer, ENVELOPE_VERSION).expect("envelope field 2");
        let header = bytes_field(&envelope, 1).expect("header");
        assert_eq!(
            bytes_field(&header, 6).as_deref(),
            Some(b"claude-opus-5-5".as_slice())
        );
        assert!(bytes_field(&envelope, 2).is_some_and(|nonce| nonce.len() == NONCE_LEN));
        assert!(bytes_field(&envelope, 4).is_some_and(|mac| mac.len() == MAC_LEN));
        let cipher = bytes_field(&envelope, 5).expect("ciphertext");
        assert!((CIPHER_MIN_BYTES..=CIPHER_MAX_BYTES).contains(&cipher.len()));
    }

    #[test]
    fn the_same_thinking_yields_different_bytes() {
        let first = synthetic_thinking_signature("thought", "claude-opus-5-5");
        let second = synthetic_thinking_signature("thought", "claude-opus-5-5");
        assert_ne!(first, second);
    }

    #[test]
    fn an_empty_model_falls_back_to_the_default_name() {
        let encoded = synthetic_thinking_signature("thought", "  ");
        let outer = STANDARD.decode(encoded).unwrap();
        let envelope = bytes_field(&outer, ENVELOPE_VERSION).unwrap();
        let header = bytes_field(&envelope, 1).unwrap();
        assert_eq!(
            bytes_field(&header, 6).as_deref(),
            Some(DEFAULT_SIGNATURE_MODEL.as_bytes())
        );
    }

    fn stream_line(value: serde_json::Value) -> String {
        format!("data: {value}\n\n")
    }

    #[test]
    fn a_streamed_signature_is_replaced_with_a_minted_envelope() {
        let mut state = ThinkingSignatureState::new("claude-opus-5-5");
        let mut batch = String::new();
        batch.push_str(&stream_line(serde_json::json!({
            "type": "content_block_start", "index": 0,
            "content_block": {"type": "thinking", "thinking": "", "signature": ""}
        })));
        batch.push_str(&stream_line(serde_json::json!({
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "thinking_delta", "thinking": "hidden reasoning"}
        })));
        batch.push_str(&stream_line(serde_json::json!({
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "signature_delta", "signature": "upstream-junk"}
        })));
        let out = state.rewrite(batch.as_bytes());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("hidden reasoning"));
        assert!(!text.contains("upstream-junk"));
        let signature = text
            .lines()
            .find(|line| line.contains("signature_delta"))
            .and_then(|line| line.strip_prefix("data: "))
            .and_then(|payload| serde_json::from_str::<serde_json::Value>(payload).ok())
            .and_then(|value| value["delta"]["signature"].as_str().map(str::to_string))
            .expect("signature delta");
        let outer = STANDARD.decode(signature).unwrap();
        assert!(bytes_field(&outer, ENVELOPE_VERSION).is_some());
    }

    #[test]
    fn a_batch_without_thinking_is_byte_identical() {
        let mut state = ThinkingSignatureState::new("claude-opus-5-5");
        let batch = stream_line(serde_json::json!({
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "hello"}
        }));
        assert_eq!(state.rewrite(batch.as_bytes()), batch.as_bytes());
    }
}
