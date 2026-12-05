use crate::common::contracts::stream::{DownstreamStreamEncoder, StreamEncodeFailure};

#[derive(Debug, Default)]
pub(super) struct GeminiSseEncoder {
    in_comment: bool,
    line_has_bytes: bool,
    event_has_bytes: bool,
    pending_cr: bool,
    prefix: [u8; 3],
    prefix_len: usize,
    prefix_checked: bool,
}

impl GeminiSseEncoder {
    fn encode(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(bytes.len());
        for &byte in bytes {
            if !self.prefix_checked {
                if byte == [0xef, 0xbb, 0xbf][self.prefix_len] {
                    self.prefix[self.prefix_len] = byte;
                    self.prefix_len += 1;
                    if self.prefix_len == self.prefix.len() {
                        self.prefix_checked = true;
                        self.prefix_len = 0;
                    }
                    continue;
                }
                self.prefix_checked = true;
                let prefix = self.prefix;
                for &pending in &prefix[..std::mem::take(&mut self.prefix_len)] {
                    self.encode_byte(pending, &mut output);
                }
            }
            self.encode_byte(byte, &mut output);
        }
        output
    }

    fn encode_byte(&mut self, byte: u8, output: &mut Vec<u8>) {
        if self.in_comment {
            if byte == b'\n' {
                self.in_comment = false;
            }
            return;
        }
        if !self.line_has_bytes && !self.pending_cr && byte == b':' {
            self.in_comment = true;
            return;
        }
        if byte == b'\r' && !self.line_has_bytes && !self.pending_cr {
            self.pending_cr = true;
            return;
        }
        if byte == b'\n' {
            if self.line_has_bytes || self.event_has_bytes {
                if self.pending_cr {
                    output.push(b'\r');
                }
                output.push(b'\n');
            }
            self.pending_cr = false;
            if self.line_has_bytes {
                self.line_has_bytes = false;
            } else {
                self.event_has_bytes = false;
            }
            return;
        }
        if self.pending_cr {
            output.push(b'\r');
            self.pending_cr = false;
        }
        output.push(byte);
        self.line_has_bytes = true;
        self.event_has_bytes = true;
    }
}

impl DownstreamStreamEncoder for GeminiSseEncoder {
    fn content_type(&self) -> &'static str {
        "text/event-stream"
    }

    fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>, StreamEncodeFailure> {
        Ok(self.encode(chunk))
    }

    fn finish(&mut self) -> Result<Vec<u8>, StreamEncodeFailure> {
        self.prefix_checked = true;
        let prefix = self.prefix;
        let prefix_len = std::mem::take(&mut self.prefix_len);
        let mut output = self.encode(&prefix[..prefix_len]);
        if self.pending_cr && self.event_has_bytes {
            output.push(b'\r');
        }
        *self = Self::default();
        Ok(output)
    }

    fn finish_error(&mut self, public_error: &serde_json::Value) -> Vec<u8> {
        *self = Self::default();
        format!("data: {public_error}\n\n").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_chunks(input: &[u8], chunk_size: usize) -> Vec<u8> {
        let mut encoder = GeminiSseEncoder::default();
        let mut output = Vec::new();
        for chunk in input.chunks(chunk_size) {
            output.extend(encoder.push(chunk).ok().unwrap());
        }
        output.extend(encoder.finish().ok().unwrap());
        output
    }

    #[test]
    fn comments_are_removed_across_every_chunk_boundary_without_changing_data_or_fields() {
        let input = b": keepalive\r\n\r\nevent: update\r\n: embedded\r\nid: req-1\r\nretry: 1000\r\ndata: {\"text\":\"a:b\"}\r\n\r\n: between\n\ndata: {\"usageMetadata\":{\"promptTokenCount\":20}}\n\n: tail";
        let expected = b"event: update\r\nid: req-1\r\nretry: 1000\r\ndata: {\"text\":\"a:b\"}\r\n\r\ndata: {\"usageMetadata\":{\"promptTokenCount\":20}}\n\n";
        for size in 1..=input.len() {
            assert_eq!(encode_chunks(input, size), expected, "chunk size {size}");
        }
    }

    #[test]
    fn ordinary_sse_bytes_done_non_comment_colons_and_utf8_are_preserved() {
        let input = "data: {\"text\":\"合成:data\"}\n\n data: not-a-comment\n\ndata: [DONE]\n\n";
        for size in 1..=input.len() {
            assert_eq!(encode_chunks(input.as_bytes(), size), input.as_bytes());
        }
    }

    #[test]
    fn comment_only_stream_has_no_output_and_error_uses_fixed_google_object() {
        assert!(encode_chunks(b": one\n\n: two\r\n\r\n", 1).is_empty());
        let mut encoder = GeminiSseEncoder::default();
        encoder.push(b": incomplete").ok().unwrap();
        let error =
            serde_json::json!({"error":{"code":503,"message":"fixed","status":"UNAVAILABLE"}});
        assert_eq!(
            encoder.finish_error(&error),
            format!("data: {error}\n\n").into_bytes()
        );
    }

    #[test]
    fn only_a_complete_initial_utf8_bom_is_removed_across_chunk_boundaries() {
        for (input, expected) in [
            (
                &b"\xef\xbb\xbf: initial comment\r\n\r\ndata: {\"text\":\"ok\"}\r\n\r\n"[..],
                &b"data: {\"text\":\"ok\"}\r\n\r\n"[..],
            ),
            (
                &b"\xef\xbb\xbfdata: {\"text\":\"ok\"}\n\n"[..],
                &b"data: {\"text\":\"ok\"}\n\n"[..],
            ),
            (&b"\xef"[..], &b"\xef"[..]),
            (&b"\xef\xbb"[..], &b"\xef\xbb"[..]),
            (&b"\xefX\n\n"[..], &b"\xefX\n\n"[..]),
            (&b"\xef\xbbX\n\n"[..], &b"\xef\xbbX\n\n"[..]),
            (
                &b"data: {}\n\n\xef\xbb\xbf: later bytes\n\n"[..],
                &b"data: {}\n\n\xef\xbb\xbf: later bytes\n\n"[..],
            ),
        ] {
            for size in 1..=input.len() {
                assert_eq!(encode_chunks(input, size), expected, "chunk size {size}");
            }
        }
    }
}
