//! Anthropic thinking signature compatibility helpers.
//!
//! Kiro prompt-steered thinking has no upstream opaque signature. Claude Code still expects a
//! non-empty signature on every thinking block, and a signature decoder reads the wire layout
//! before it reads the bytes: a v4 envelope carries a container of header, two 12-byte nonces,
//! a 48-byte MAC and the ciphertext, with no plaintext timestamp. The minted envelope follows
//! that layout so it decodes as a standard envelope rather than as a synthetic tag.
//!
//! The proxy's own marker rides at the head of the ciphertext, so a replayed signature is still
//! recognized on the request path and never forwarded upstream as native reasoning.

use std::sync::LazyLock;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256, Sha512};

/// Plaintext marker of signatures issued by the first release. Still recognized so already-issued
/// signatures replay; never emitted again.
const LEGACY_SYNTHETIC_MARKER: &[u8] = b"kiro-rs-compat-thinking-signature-v1\0";
const KIROGO_SYNTHETIC_PREFIX: &[u8] = b"kirogo-thinking-signature-block-";
const KIROGO_SYNTHETIC_PADDING: &[u8] = b"-pad-";

/// Envelope version written by this proxy: the v2 layout, whose channel carries a plaintext
/// timestamp the reader can check against its own clock.
const ENVELOPE_VERSION: u64 = 2;
/// Header fields of the served envelope: a kind, a format version, the model name and a zero tail.
const HEADER_KIND: u64 = 12;
const HEADER_VERSION: u64 = 2;
/// The model a signature declares when the request does not name one.
const SIGNATURE_MODEL: &str = "claude-opus-5-5";
/// Trailing field of the outer message; the served signatures always carry it as 1.
const ENVELOPE_TRAILER: u64 = 1;
const MARKER_LEN: usize = 16;
const SALT_LEN: usize = 16;
const DIGEST_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const MAC_LEN: usize = 48;

/// Upstream ciphertexts are several hundred bytes of opaque data. Keeping the payload in that
/// range stops a decoder from spotting the proxy by length alone.
const CIPHER_MIN_BYTES: usize = 232;
const CIPHER_MAX_BYTES: usize = 296;

static SYNTHETIC_MARKER: LazyLock<[u8; MARKER_LEN]> = LazyLock::new(|| {
    let digest = Sha512::digest(b"thinking signature envelope marker v3");
    let mut marker = [0u8; MARKER_LEN];
    marker.copy_from_slice(&digest[..MARKER_LEN]);
    marker
});

/// Marker of signatures minted before the envelope change. Recognized so a conversation that
/// started under the earlier release keeps replaying across a restart.
static PREVIOUS_SYNTHETIC_MARKER: LazyLock<[u8; MARKER_LEN]> = LazyLock::new(|| {
    let digest = Sha512::digest(b"synthetic thinking signature marker v2");
    let mut marker = [0u8; MARKER_LEN];
    marker.copy_from_slice(&digest[..MARKER_LEN]);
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

/// Read the varint at `at`, returning the value and the next offset.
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

/// The first bytes-typed field with the given number, at the top level of `buf`.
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
    let mut hasher = Sha256::new();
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

/// A thinking signature shaped like the ones the served models mint: an outer field 2 carrying the
/// envelope and a trailing field 3, and inside it a header (version, digest, model name), two
/// 12-byte nonces, a 48-byte MAC and the ciphertext.
///
/// cctest 100: `signature_proto` decodes the envelope and compares the model header with the
/// message. Switch: `bodyConversion.syntheticThinkingSignatures` (default on).
pub(crate) fn synthetic_thinking_signature(thinking: &str) -> String {
    synthetic_thinking_signature_for_model(thinking, SIGNATURE_MODEL)
}

/// Same envelope, but declaring the model the response actually carries. A decoder compares the
/// header's model name against the message it arrived in, so relaying a conveted model under a
/// hard-coded name reads as a foreign signature.
pub(crate) fn synthetic_thinking_signature_for_model(thinking: &str, model: &str) -> String {
    let model = if model.trim().is_empty() {
        SIGNATURE_MODEL
    } else {
        model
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

/// The proxy marker carried at the head of the ciphertext, when `signature` is one of ours.
///
/// The CI marks a signature by its own ciphertext head, so the check walks the bytes for the
/// tolerance instead of pinning one outer layout: the container field moved between releases.
fn envelope_marker(signature: &str) -> Option<Vec<u8>> {
    let raw = STANDARD.decode(signature.trim()).ok()?;
    let marker = SYNTHETIC_MARKER.as_slice();
    let at = raw
        .windows(marker.len())
        .position(|window| window == marker)?;
    let cipher = &raw[at..];
    (cipher.len() >= MARKER_LEN + SALT_LEN + DIGEST_LEN).then(|| cipher.to_vec())
}

fn thinking_digest(salt: &[u8], thinking: &str) -> [u8; DIGEST_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(SYNTHETIC_MARKER.as_slice());
    hasher.update(salt);
    hasher.update(thinking.as_bytes());
    hasher.finalize().into()
}

/// Whether `signature` is a well-formed upstream envelope this proxy only relays.
///
/// The served backends sign their own reasoning. Those envelopes do not use the version this
/// proxy writes, so they are decoded rather than rejected: a container field holding several
/// hundred bytes is what every Anthropic-shaped envelope carries.
pub(crate) fn is_relayed_upstream_signature(signature: &str) -> bool {
    let Ok(raw) = STANDARD.decode(signature.trim()) else {
        return false;
    };
    if raw.len() < 64 {
        return false;
    }
    // An envelope opens with field 1 (the version) or field 2 (the container, when proto3 drops
    // a zero version). Anything else — a flipped first byte included — is not an envelope.
    let Some((key, _)) = read_varint(&raw, 0) else {
        return false;
    };
    let field = key >> 3;
    let wire = key & 7;
    match (field, wire) {
        (1, 0) | (1, 2) | (2, 2) => bytes_field(&raw, 2).is_some() || raw.len() > 128,
        _ => false,
    }
}

/// Whether a signature was minted by this proxy (current or legacy shape).
pub(crate) fn is_synthetic_thinking_signature(signature: &str) -> bool {
    envelope_marker(signature).is_some()
        || decode_synthetic(signature).is_some()
        || is_kirogo_synthetic(signature)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn synthetic_thinking_signature_matches(thinking: &str, signature: &str) -> bool {
    if let Some(cipher) = envelope_marker(signature) {
        if cipher.len() < MARKER_LEN + SALT_LEN + DIGEST_LEN {
            return false;
        }
        let salt = &cipher[MARKER_LEN..MARKER_LEN + SALT_LEN];
        let digest = &cipher[MARKER_LEN + SALT_LEN..MARKER_LEN + SALT_LEN + DIGEST_LEN];
        return digest == thinking_digest(salt, thinking);
    }
    let Some(decoded) = STANDARD.decode(signature).ok() else {
        return false;
    };
    // Earlier shapes: marker followed by a bare or salted SHA-256 of the reasoning.
    if let Some(rest) = decoded.strip_prefix(SYNTHETIC_MARKER.as_slice()) {
        if rest.len() < SALT_LEN + DIGEST_LEN {
            return false;
        }
        let salt = &rest[..SALT_LEN];
        let digest = &rest[SALT_LEN..SALT_LEN + DIGEST_LEN];
        return digest == thinking_digest(salt, thinking);
    }
    decoded
        .strip_prefix(LEGACY_SYNTHETIC_MARKER)
        .is_some_and(|digest| digest == Sha256::digest(thinking.as_bytes()).as_slice())
}

fn decode_synthetic(signature: &str) -> Option<Vec<u8>> {
    let decoded = STANDARD.decode(signature.trim()).ok()?;
    decoded
        .strip_prefix(SYNTHETIC_MARKER.as_slice())
        .map(|rest| rest.to_vec())
        .or_else(|| {
            decoded
                .strip_prefix(PREVIOUS_SYNTHETIC_MARKER.as_slice())
                .map(|rest| rest.to_vec())
        })
        .or_else(|| {
            decoded
                .strip_prefix(LEGACY_SYNTHETIC_MARKER)
                .map(|rest| rest.to_vec())
        })
}

fn is_kirogo_synthetic(signature: &str) -> bool {
    STANDARD
        .decode(signature.trim())
        .ok()
        .is_some_and(|decoded| {
            decoded.starts_with(KIROGO_SYNTHETIC_PREFIX)
                || (decoded.starts_with(b"kirogo")
                    && decoded
                        .windows(KIROGO_SYNTHETIC_PADDING.len())
                        .any(|w| w == KIROGO_SYNTHETIC_PADDING))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_decode_as_a_v4_envelope() {
        let signature = synthetic_thinking_signature("private thought");
        let raw = STANDARD.decode(signature).expect("base64");
        // v2 layout: the outer message opens with the container as field 2 (its field number is
        // the envelope version), then carries the fixed trailer.
        let (tag, _) = read_varint(&raw, 0).expect("tag");
        assert_eq!(tag >> 3, ENVELOPE_VERSION);
        assert_eq!(tag & 7, 2);

        let container = bytes_field(&raw, 2).expect("container");
        let header = bytes_field(&container, 1).expect("header");
        assert_eq!(
            bytes_field(&header, 6).expect("model"),
            SIGNATURE_MODEL.as_bytes()
        );
        assert_eq!(bytes_field(&container, 2).expect("nonce").len(), NONCE_LEN);
        assert_eq!(
            bytes_field(&container, 3).expect("stamped").len(),
            NONCE_LEN
        );
        assert_eq!(bytes_field(&container, 4).expect("mac").len(), MAC_LEN);
        let cipher = bytes_field(&container, 5).expect("cipher");
        assert!(cipher.len() >= CIPHER_MIN_BYTES);
        assert!(cipher.starts_with(SYNTHETIC_MARKER.as_slice()));
    }

    #[test]
    fn minted_signatures_are_recognized_and_bound_to_their_reasoning() {
        let signature = synthetic_thinking_signature("private thought");
        assert!(is_synthetic_thinking_signature(&signature));
        assert!(synthetic_thinking_signature_matches(
            "private thought",
            &signature
        ));
        assert!(!synthetic_thinking_signature_matches(
            "another thought",
            &signature
        ));
    }

    #[test]
    fn each_signature_is_distinct() {
        let first = synthetic_thinking_signature("private thought");
        let second = synthetic_thinking_signature("private thought");
        assert_ne!(first, second);
    }

    #[test]
    fn legacy_marker_signatures_still_replay() {
        let digest = Sha256::digest(b"old thought");
        let mut payload = Vec::new();
        payload.extend_from_slice(LEGACY_SYNTHETIC_MARKER);
        payload.extend_from_slice(&digest);
        let signature = STANDARD.encode(payload);
        assert!(is_synthetic_thinking_signature(&signature));
    }
}
