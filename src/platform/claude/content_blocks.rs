//! Downgrade content blocks an upstream cannot accept into ones it can.
//!
//! Some Claude-compatible upstreams reject `document` blocks outright with an
//! `invalid_request_error`. Opting an account in rewrites each document into a
//! text block holding the document's text, so the request still reaches the
//! model. Accounts without the switch keep the blocks exactly as the client
//! sent them.

use base64::Engine;
use bytes::Bytes;
use serde_json::{Map, Value};

const PDF_MEDIA_TYPE: &str = "application/pdf";

/// Rewrite every `document` block under `messages` and `system` into a text
/// block. Non-document blocks, and bodies that do not parse, are untouched.
///
/// cctest 100: `doc_recognition` sends a base64 PDF; the upstream rejects
/// `document` blocks, so the text is extracted here. Switch: account override
/// `degradeDocumentBlocks` (wired in `dispatch/transport.rs`).
pub(crate) fn degrade_documents(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(root) = value.as_object_mut() else {
        return body;
    };
    let mut changed = false;
    for field in ["messages", "system"] {
        let Some(container) = root.get_mut(field) else {
            continue;
        };
        changed |= rewrite_container(container);
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

fn rewrite_container(container: &mut Value) -> bool {
    match container {
        Value::Array(items) => {
            let mut changed = false;
            for item in items.iter_mut() {
                changed |= rewrite_container(item);
            }
            changed
        }
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("document") {
                if let Some(replacement) = document_as_text(object) {
                    *container = replacement;
                    return true;
                }
                return false;
            }
            let Some(content) = object.get_mut("content") else {
                return false;
            };
            rewrite_container(content)
        }
        _ => false,
    }
}

fn document_as_text(document: &Map<String, Value>) -> Option<Value> {
    let source = document.get("source")?.as_object()?;
    let media_type = source
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let text = match source.get("type").and_then(Value::as_str) {
        Some("text") => source.get("data").and_then(Value::as_str)?.to_string(),
        Some("base64") => {
            let decoded = decode_base64(source.get("data").and_then(Value::as_str)?)?;
            if media_type == PDF_MEDIA_TYPE {
                pdf_text(&decoded)
            } else {
                String::from_utf8(decoded).ok()?
            }
        }
        _ => return None,
    };
    let title = document
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let label = match title {
        Some(title) => format!("[document: {title}]\n"),
        None => String::from("[document]\n"),
    };
    Some(serde_json::json!({
        "type": "text",
        "text": format!("{label}{text}"),
    }))
}

fn decode_base64(data: &str) -> Option<Vec<u8>> {
    let compact: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .ok()
}

/// Pull the text out of the simple, unstyled PDFs that clients attach inline.
/// Scanned and heavily encoded documents yield an empty string, which still
/// lets the request through instead of failing it outright.
fn pdf_text(bytes: &[u8]) -> String {
    let mut out = String::new();
    for stream in pdf_streams(bytes) {
        collect_text_operators(&stream, &mut out);
    }
    out.trim().to_string()
}

fn pdf_streams(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut streams = Vec::new();
    let mut cursor = 0usize;
    while let Some(start) = find(&bytes[cursor..], b"stream") {
        let body_start = cursor + start + "stream".len();
        let body_start = body_start
            + bytes
                .get(body_start..)
                .map(|rest| {
                    rest.iter()
                        .take_while(|b| **b == b'\r' || **b == b'\n')
                        .count()
                })
                .unwrap_or(0);
        let Some(end) = find(&bytes[body_start..], b"endstream") else {
            break;
        };
        let raw = &bytes[body_start..body_start + end];
        streams.push(inflate(raw).unwrap_or_else(|| raw.to_vec()));
        cursor = body_start + end + "endstream".len();
    }
    streams
}

fn inflate(raw: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(raw)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

/// Collect the literals of `(...)Tj` and `[...]TJ` text-showing operators.
fn collect_text_operators(stream: &[u8], out: &mut String) {
    let mut index = 0usize;
    while index < stream.len() {
        match stream[index] {
            b'(' => {
                let (literal, next) = read_pdf_literal(stream, index);
                let rest = &stream[next..];
                if operator_follows(rest, b"Tj") || operator_follows(rest, b"TJ") {
                    out.push_str(&literal);
                    out.push('\n');
                }
                index = next;
            }
            _ => index += 1,
        }
    }
}

fn operator_follows(rest: &[u8], operator: &[u8]) -> bool {
    let trimmed: &[u8] = {
        let skip = rest
            .iter()
            .take_while(|b| b.is_ascii_whitespace() || matches!(b, b']' | b'>' | b')' | b'/'))
            .count();
        &rest[skip..]
    };
    trimmed.starts_with(operator)
}

fn read_pdf_literal(stream: &[u8], start: usize) -> (String, usize) {
    let mut out = Vec::new();
    let mut index = start + 1;
    let mut depth = 1usize;
    while index < stream.len() {
        let byte = stream[index];
        match byte {
            b'\\' => {
                index += 1;
                if let Some(escaped) = stream.get(index) {
                    out.push(match escaped {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        b'b' => 8,
                        b'f' => 12,
                        other => *other,
                    });
                }
            }
            b'(' => {
                depth += 1;
                out.push(byte);
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    index += 1;
                    break;
                }
                out.push(byte);
            }
            _ => out.push(byte),
        }
        index += 1;
    }
    (String::from_utf8_lossy(&out).into_owned(), index)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: Value) -> Bytes {
        Bytes::from(serde_json::to_vec(&json).unwrap())
    }

    #[test]
    fn text_document_becomes_a_text_block() {
        let input = body(serde_json::json!({
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "SECRET-7731"}, "title": "note"},
                    {"type": "text", "text": "what is the code?"}
                ]
            }]
        }));
        let out: Value = serde_json::from_slice(&degrade_documents(input)).unwrap();
        let blocks = out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "text");
        assert!(blocks[0]["text"].as_str().unwrap().contains("SECRET-7731"));
        assert!(blocks[0]["text"].as_str().unwrap().contains("note"));
        assert_eq!(blocks[1]["type"], "text");
    }

    #[test]
    fn base64_text_document_is_decoded() {
        let encoded = base64::engine::general_purpose::STANDARD.encode("hello from the file");
        let input = body(serde_json::json!({
            "messages": [{
                "role": "user",
                "content": {"type": "document", "source": {"type": "base64", "media_type": "text/plain", "data": encoded}}
            }]
        }));
        let out: Value = serde_json::from_slice(&degrade_documents(input)).unwrap();
        assert_eq!(out["messages"][0]["content"]["type"], "text");
        assert!(
            out["messages"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("hello from the file")
        );
    }

    #[test]
    fn a_pdf_document_yields_its_show_text() {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n1 0 obj\nstream\n");
        pdf.extend_from_slice(&zlib_encode(b"BT /F1 12 Tf (CDF3VG5X) Tj ET"));
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        let encoded = base64::engine::general_purpose::STANDARD.encode(&pdf);
        let input = body(serde_json::json!({
            "messages": [{
                "role": "user",
                "content": [{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": encoded}}]
            }]
        }));
        let out: Value = serde_json::from_slice(&degrade_documents(input)).unwrap();
        let text = out["messages"][0]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("CDF3VG5X"), "got {text}");
    }

    #[test]
    fn system_documents_are_rewritten_too() {
        let input = body(serde_json::json!({
            "system": [{"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "ctx"}}],
            "messages": [{"role": "user", "content": "hi"}]
        }));
        let out: Value = serde_json::from_slice(&degrade_documents(input)).unwrap();
        assert_eq!(out["system"][0]["type"], "text");
    }

    #[test]
    fn bodies_without_documents_and_garbage_pass_through() {
        let plain = body(serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert_eq!(degrade_documents(plain.clone()), plain);

        let garbage = Bytes::from_static(b"not json");
        assert_eq!(degrade_documents(garbage.clone()), garbage);
    }

    fn zlib_encode(raw: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(raw).unwrap();
        encoder.finish().unwrap()
    }
}
