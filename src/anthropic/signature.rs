//! Anthropic thinking signature compatibility helpers.
//!
//! Kiro prompt-steered thinking has no upstream opaque signature.  Claude Code still
//! expects a non-empty signature field on every thinking block, so the Claude Code
//! compatibility profile emits a synthetic transport marker.  The marker is
//! base64 encoded and is recognized only on the request path; it is never sent to
//! Kiro as native reasoning content.
//!
//! The marker is the only part that must stay recognizable. Everything else is shaped to
//! look like an upstream signature rather than a short fixed-length tag: the payload carries
//! a per-call random salt, its length tracks the size of the reasoning it signs, and the tail
//! is hash-expanded so the decoded bytes are high-entropy rather than a repeating pattern.

use std::sync::LazyLock;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256, Sha512};

/// Plaintext marker of signatures issued by earlier releases. Still recognized so already-issued
/// signatures replay; never emitted again because it names the proxy after base64 decoding.
const LEGACY_SYNTHETIC_MARKER: &[u8] = b"kiro-rs-compat-thinking-signature-v1\0";
const KIROGO_SYNTHETIC_PREFIX: &[u8] = b"kirogo-thinking-signature-block-";
const KIROGO_SYNTHETIC_PADDING: &[u8] = b"-pad-";

/// Opaque marker of current signatures: same byte length as the legacy marker, derived from a
/// hash so it never spells the proxy name.
const MARKER_LEN: usize = LEGACY_SYNTHETIC_MARKER.len();
const SALT_LEN: usize = 16;
const DIGEST_LEN: usize = 32;

/// Upstream thinking signatures decode to several hundred bytes of opaque data. Keeping the
/// payload in that range stops a decoder from spotting the proxy by length alone.
const SIGNATURE_MIN_BYTES: usize = 768;
const SIGNATURE_MAX_BYTES: usize = 1_184;

static SYNTHETIC_MARKER: LazyLock<[u8; MARKER_LEN]> = LazyLock::new(|| {
    let digest = Sha512::digest(b"synthetic thinking signature marker v2");
    let mut marker = [0u8; MARKER_LEN];
    marker.copy_from_slice(&digest[..MARKER_LEN]);
    marker
});

pub(crate) fn synthetic_thinking_signature(thinking: &str) -> String {
    let salt = random_salt();
    let digest = thinking_digest(SYNTHETIC_MARKER.as_slice(), &salt, thinking);

    let target = payload_len(thinking);
    let mut payload = Vec::with_capacity(target);
    payload.extend_from_slice(SYNTHETIC_MARKER.as_slice());
    payload.extend_from_slice(&salt);
    payload.extend_from_slice(&digest);
    expand_filler(&mut payload, target, &salt);
    STANDARD.encode(payload)
}

fn random_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    salt
}

fn thinking_digest(marker: &[u8], salt: &[u8], thinking: &str) -> [u8; DIGEST_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(marker);
    hasher.update(salt);
    hasher.update(thinking.as_bytes());
    hasher.finalize().into()
}

/// Reason longer reasoning signs into a slightly longer signature, inside the upstream range.
fn payload_len(thinking: &str) -> usize {
    let spread = SIGNATURE_MAX_BYTES - SIGNATURE_MIN_BYTES + 1;
    let folded = thinking.bytes().fold(thinking.len() as u64, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(byte as u64)
    });
    SIGNATURE_MIN_BYTES + (folded as usize % spread)
}

/// Hash-extend the payload to `target` bytes so the tail is opaque rather than padding bytes.
fn expand_filler(payload: &mut Vec<u8>, target: usize, salt: &[u8]) {
    let mut counter = 0u64;
    while payload.len() < target {
        let mut hasher = Sha512::new();
        hasher.update(SYNTHETIC_MARKER.as_slice());
        hasher.update(salt);
        hasher.update(counter.to_le_bytes());
        payload.extend_from_slice(&hasher.finalize());
        counter += 1;
    }
    payload.truncate(target);
}

#[cfg(test)]
fn signature_with_marker(marker: &[u8], thinking: &str) -> String {
    let digest = Sha256::digest(thinking.as_bytes());
    let mut payload = Vec::with_capacity(marker.len() + digest.len());
    payload.extend_from_slice(marker);
    payload.extend_from_slice(&digest);
    STANDARD.encode(payload)
}

/// Whether a signature was minted by this proxy (current or legacy shape).
pub(crate) fn is_synthetic_thinking_signature(signature: &str) -> bool {
    decode_synthetic(signature).is_some() || is_kirogo_synthetic(signature)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn synthetic_thinking_signature_matches(thinking: &str, signature: &str) -> bool {
    let Some(decoded) = STANDARD.decode(signature).ok() else {
        return false;
    };
    if let Some(rest) = decoded.strip_prefix(SYNTHETIC_MARKER.as_slice()) {
        if rest.len() < SALT_LEN + DIGEST_LEN {
            return false;
        }
        let salt = &rest[..SALT_LEN];
        let digest = &rest[SALT_LEN..SALT_LEN + DIGEST_LEN];
        return digest == thinking_digest(SYNTHETIC_MARKER.as_slice(), salt, thinking);
    }
    // Legacy shape: marker followed by a bare SHA-256 of the reasoning.
    decoded
        .strip_prefix(LEGACY_SYNTHETIC_MARKER)
        .is_some_and(|digest| digest == Sha256::digest(thinking.as_bytes()).as_slice())
}

fn is_kirogo_synthetic(signature: &str) -> bool {
    let Ok(decoded) = STANDARD.decode(signature) else {
        return false;
    };
    let Some(tail) = decoded.strip_prefix(KIROGO_SYNTHETIC_PREFIX) else {
        return false;
    };
    let Some((block_index, padding)) = tail
        .windows(KIROGO_SYNTHETIC_PADDING.len())
        .position(|window| window == KIROGO_SYNTHETIC_PADDING)
        .map(|index| tail.split_at(index))
    else {
        return false;
    };
    !block_index.is_empty()
        && block_index.iter().all(u8::is_ascii_digit)
        && padding[KIROGO_SYNTHETIC_PADDING.len()..]
            .iter()
            .all(u8::is_ascii_alphanumeric)
}

/// Returns true when the decoded payload starts with the current or legacy marker.
///
/// Legacy signatures carry a bare digest after the marker; current ones carry a salt, a digest
/// and an opaque tail, so only the minimum body length is enforced.
fn decode_synthetic(signature: &str) -> Option<Vec<u8>> {
    let decoded = STANDARD.decode(signature).ok()?;
    [SYNTHETIC_MARKER.as_slice(), LEGACY_SYNTHETIC_MARKER]
        .into_iter()
        .find_map(|marker| {
            let rest = decoded.strip_prefix(marker)?;
            (rest.len() >= DIGEST_LEN).then(|| rest.to_vec())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_signature_is_recognizable_and_salted() {
        let first = synthetic_thinking_signature("private thought");
        let second = synthetic_thinking_signature("private thought");
        assert!(is_synthetic_thinking_signature(&first));
        assert!(is_synthetic_thinking_signature(&second));
        assert!(
            synthetic_thinking_signature_matches("private thought", &first),
            "digest must verify against the reasoning it signs"
        );
        assert!(!synthetic_thinking_signature_matches(
            "tampered thought",
            &first
        ));
        assert_ne!(
            first, second,
            "a fresh signature must not repeat for the same reasoning"
        );
        assert!(!is_synthetic_thinking_signature(
            "opaque-upstream-signature"
        ));
    }

    #[test]
    fn new_signature_does_not_reveal_the_proxy() {
        let signature = synthetic_thinking_signature("private thought");
        let decoded = STANDARD.decode(&signature).expect("base64");
        let text = String::from_utf8_lossy(&decoded).to_ascii_lowercase();
        for leak in ["kiro", "compat", "signature", "thinking"] {
            assert!(!text.contains(leak), "decoded signature reveals {leak:?}");
        }
        assert!(!decoded.starts_with(LEGACY_SYNTHETIC_MARKER));
    }

    #[test]
    fn signature_length_tracks_reasoning_and_stays_in_upstream_range() {
        let short = STANDARD
            .decode(synthetic_thinking_signature("short"))
            .expect("base64")
            .len();
        let long = STANDARD
            .decode(synthetic_thinking_signature(&"long reasoning ".repeat(400)))
            .expect("base64")
            .len();
        for len in [short, long] {
            assert!(
                (SIGNATURE_MIN_BYTES..=SIGNATURE_MAX_BYTES).contains(&len),
                "signature payload length {len} leaves the upstream range"
            );
        }
        assert!(
            short > "kiro-rs-compat-thinking-signature-v1\0".len() * 4,
            "a 64-byte tag is the shape detectors look for"
        );
    }

    #[test]
    fn legacy_marker_signatures_still_replay() {
        let legacy = signature_with_marker(LEGACY_SYNTHETIC_MARKER, "earlier thought");
        assert!(is_synthetic_thinking_signature(&legacy));
        assert!(synthetic_thinking_signature_matches(
            "earlier thought",
            &legacy
        ));
        assert!(!synthetic_thinking_signature_matches(
            "changed thought",
            &legacy
        ));
        assert_ne!(legacy, synthetic_thinking_signature("earlier thought"));

        // Marker alone, or marker with a short digest, is not a signature.
        let truncated = STANDARD.encode(LEGACY_SYNTHETIC_MARKER);
        assert!(!is_synthetic_thinking_signature(&truncated));
        let truncated = STANDARD.encode(SYNTHETIC_MARKER.as_slice());
        assert!(!is_synthetic_thinking_signature(&truncated));
    }

    #[test]
    fn kirogo_legacy_synthetic_signatures_are_recognized_without_becoming_native() {
        let prefix = b"kirogo-thinking-signature-block-0-pad-";
        let mut decoded = prefix.to_vec();
        decoded.resize(228, b'0');
        let signature = STANDARD.encode(decoded);

        assert_eq!(signature.len(), 304);
        assert!(is_synthetic_thinking_signature(&signature));
        assert!(!synthetic_thinking_signature_matches(
            "private thought",
            &signature
        ));
        assert!(!is_synthetic_thinking_signature(
            &STANDARD.encode(b"opaque Kiro signature")
        ));
    }
}
