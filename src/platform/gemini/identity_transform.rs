use crate::common::contracts::sse::ParsedSseEvent;
use crate::platform::stream::StreamTransform;

#[derive(Debug, Default)]
pub(crate) struct GeminiIdentityTransform;

impl StreamTransform for GeminiIdentityTransform {
    #[cfg(test)]
    fn process(&mut self, event: &[u8]) -> Vec<u8> {
        event.to_vec()
    }
    #[cfg(test)]
    fn finish(&mut self) -> Vec<u8> {
        Vec::new()
    }
    fn process_parsed(&mut self, event: ParsedSseEvent) -> Vec<ParsedSseEvent> {
        vec![event]
    }
    fn finish_parsed(&mut self) -> Vec<ParsedSseEvent> {
        Vec::new()
    }
    fn take_pending_fatal_error(&mut self) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_preserves_exact_event_and_has_no_tail_or_error() {
        let mut transform = GeminiIdentityTransform;
        let raw = bytes::Bytes::from_static(b"data: {\"candidates\":[]}\r\n\r\n");
        let parsed = ParsedSseEvent {
            original: raw.clone(),
            lines: Vec::new(),
            joined: crate::common::contracts::sse::SseJoinedValue::None,
            event_name_range: None,
            valid_utf8: true,
            lossy_diagnostics: None,
            dirty: false,
            rendered: None,
            json_parse_count: 0,
        };
        let output = transform.process_parsed(parsed);
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].original, raw);
        assert!(!output[0].dirty);
        assert!(transform.finish_parsed().is_empty());
        assert!(transform.take_pending_fatal_error().is_none());
    }
}
