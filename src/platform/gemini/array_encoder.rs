use serde_json::Value;

#[cfg(test)]
use crate::common::contracts::sse::ParsedSseEvent;

const MAX_EVENT_BYTES: usize = super::stream::MAX_RESPONSE_PAYLOAD_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GeminiArrayEncodeErrorKind {
    InvalidUtf8,
    InvalidJson,
    NonObject,
    IncompleteEvent,
    EventTooLarge,
    AlreadyFailed,
    #[cfg(test)]
    MixedInput,
    InvalidErrorObject,
}

impl GeminiArrayEncodeErrorKind {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::InvalidUtf8 => "stream_array_invalid_utf8",
            Self::InvalidJson => "stream_array_invalid_json",
            Self::NonObject => "stream_array_non_object",
            Self::IncompleteEvent => "stream_array_incomplete_event",
            Self::EventTooLarge => "stream_array_event_limit",
            Self::AlreadyFailed => "stream_array_already_failed",
            #[cfg(test)]
            Self::MixedInput => "stream_array_mixed_input",
            Self::InvalidErrorObject => "stream_array_invalid_error_object",
        }
    }
}

pub(crate) struct GeminiArrayEncodeError {
    pub(crate) kind: GeminiArrayEncodeErrorKind,
    pub(crate) encoded_prefix: Vec<u8>,
}

impl std::fmt::Debug for GeminiArrayEncodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GeminiArrayEncodeError")
            .field("reason", &self.kind.reason())
            .field("encoded_prefix_bytes", &self.encoded_prefix.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Open,
    Failed,
    Closed,
}

pub(crate) struct GeminiArrayEncoder {
    pending: Vec<u8>,
    line_start: usize,
    wrote_any: bool,
    state: State,
    event_limit: usize,
    at_start: bool,
}

impl std::fmt::Debug for GeminiArrayEncoder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GeminiArrayEncoder")
            .field("pending_bytes", &self.pending.len())
            .field("wrote_any", &self.wrote_any)
            .field("state", &self.state)
            .finish()
    }
}

impl Default for GeminiArrayEncoder {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            line_start: 0,
            wrote_any: false,
            state: State::Open,
            event_limit: MAX_EVENT_BYTES,
            at_start: true,
        }
    }
}

fn data_value(frame: &[u8], at_start: bool) -> Result<Option<Value>, GeminiArrayEncodeErrorKind> {
    let text = std::str::from_utf8(frame).map_err(|_| GeminiArrayEncodeErrorKind::InvalidUtf8)?;
    let text = if at_start {
        text.strip_prefix('\u{feff}').unwrap_or(text)
    } else {
        text
    };
    let mut joined = String::new();
    let mut saw_data = false;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        if saw_data {
            joined.push('\n');
        }
        saw_data = true;
        joined.push_str(data.strip_prefix(' ').unwrap_or(data));
    }
    let data = joined.trim();
    if !saw_data || data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    let value =
        serde_json::from_str::<Value>(data).map_err(|_| GeminiArrayEncodeErrorKind::InvalidJson)?;
    if !value.is_object() {
        return Err(GeminiArrayEncodeErrorKind::NonObject);
    }
    Ok(Some(value))
}

#[cfg(test)]
fn complete_event(frame: &[u8]) -> bool {
    let mut line_start = 0;
    for (index, byte) in frame.iter().enumerate() {
        if *byte == b'\n' {
            let line = &frame[line_start..index];
            if line.is_empty() || line == b"\r" {
                return index + 1 == frame.len();
            }
            line_start = index + 1;
        }
    }
    false
}

#[cfg(test)]
fn parsed_data_value(
    event: &ParsedSseEvent,
    at_start: bool,
) -> Result<Option<Value>, GeminiArrayEncodeErrorKind> {
    if !event.dirty {
        return data_value(&event.original, at_start);
    }
    let mut joined = String::new();
    let mut saw_data = false;
    for line in event.lines.iter().filter(|line| !line.dropped) {
        let Some(data) = line.data.as_ref() else {
            continue;
        };
        if saw_data {
            joined.push('\n');
        }
        saw_data = true;
        if data.rewrite_style.is_some() {
            let value = data
                .value
                .as_ref()
                .ok_or(GeminiArrayEncodeErrorKind::InvalidJson)?;
            joined.push_str(
                &serde_json::to_string(value)
                    .map_err(|_| GeminiArrayEncodeErrorKind::InvalidJson)?,
            );
        } else {
            let bytes = event
                .original
                .get(data.data_range.clone())
                .ok_or(GeminiArrayEncodeErrorKind::InvalidJson)?;
            let text =
                std::str::from_utf8(bytes).map_err(|_| GeminiArrayEncodeErrorKind::InvalidUtf8)?;
            joined.push_str(text.strip_prefix(' ').unwrap_or(text));
        }
    }
    let text = joined.trim();
    if !saw_data || text.is_empty() || text == "[DONE]" {
        return Ok(None);
    }
    let value =
        serde_json::from_str::<Value>(text).map_err(|_| GeminiArrayEncodeErrorKind::InvalidJson)?;
    value
        .is_object()
        .then_some(Some(value))
        .ok_or(GeminiArrayEncodeErrorKind::NonObject)
}

impl GeminiArrayEncoder {
    fn fail(
        &mut self,
        kind: GeminiArrayEncodeErrorKind,
        encoded_prefix: Vec<u8>,
    ) -> GeminiArrayEncodeError {
        self.pending.clear();
        self.line_start = 0;
        self.state = State::Failed;
        GeminiArrayEncodeError {
            kind,
            encoded_prefix,
        }
    }

    fn append(
        &mut self,
        value: &Value,
        output: &mut Vec<u8>,
    ) -> Result<(), GeminiArrayEncodeErrorKind> {
        if !value.is_object() {
            return Err(GeminiArrayEncodeErrorKind::NonObject);
        }
        let serialized =
            serde_json::to_vec(value).map_err(|_| GeminiArrayEncodeErrorKind::InvalidJson)?;
        output.push(if self.wrote_any { b',' } else { b'[' });
        output.extend_from_slice(&serialized);
        self.wrote_any = true;
        if value.get("error").is_some_and(Value::is_object) {
            output.push(b']');
            self.state = State::Closed;
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Vec<u8>, GeminiArrayEncodeError> {
        match self.state {
            State::Closed => return Ok(Vec::new()),
            State::Failed => {
                return Err(self.fail(GeminiArrayEncodeErrorKind::AlreadyFailed, Vec::new()));
            }
            State::Open => {}
        }
        let mut output = Vec::new();
        for byte in bytes {
            if self.pending.len() >= self.event_limit {
                return Err(self.fail(GeminiArrayEncodeErrorKind::EventTooLarge, output));
            }
            self.pending.push(*byte);
            if *byte != b'\n' {
                continue;
            }
            let line = &self.pending[self.line_start..self.pending.len() - 1];
            let blank = line.is_empty() || line == b"\r";
            self.line_start = self.pending.len();
            if !blank {
                continue;
            }
            let value = match data_value(&self.pending, self.at_start) {
                Ok(value) => value,
                Err(kind) => return Err(self.fail(kind, output)),
            };
            self.at_start = false;
            self.pending.clear();
            self.line_start = 0;
            if let Some(value) = value {
                if let Err(kind) = self.append(&value, &mut output) {
                    return Err(self.fail(kind, output));
                }
                if self.state == State::Closed {
                    break;
                }
            }
        }
        Ok(output)
    }

    #[cfg(test)]
    pub(crate) fn push_parsed(
        &mut self,
        event: &ParsedSseEvent,
    ) -> Result<Vec<u8>, GeminiArrayEncodeError> {
        match self.state {
            State::Closed => return Ok(Vec::new()),
            State::Failed => {
                return Err(self.fail(GeminiArrayEncodeErrorKind::AlreadyFailed, Vec::new()));
            }
            State::Open => {}
        }
        if !self.pending.is_empty() {
            return Err(self.fail(GeminiArrayEncodeErrorKind::MixedInput, Vec::new()));
        }
        if event.original.len() > self.event_limit {
            return Err(self.fail(GeminiArrayEncodeErrorKind::EventTooLarge, Vec::new()));
        }
        if !event.valid_utf8 {
            return Err(self.fail(GeminiArrayEncodeErrorKind::InvalidUtf8, Vec::new()));
        }
        if !complete_event(&event.original) {
            return Err(self.fail(GeminiArrayEncodeErrorKind::IncompleteEvent, Vec::new()));
        }
        let mut output = Vec::new();
        if let Some(value) = event.joined_value() {
            if let Err(kind) = self.append(value, &mut output) {
                return Err(self.fail(kind, output));
            }
        } else {
            match parsed_data_value(event, self.at_start) {
                Ok(Some(value)) => {
                    if let Err(kind) = self.append(&value, &mut output) {
                        return Err(self.fail(kind, output));
                    }
                }
                Ok(None) => {}
                Err(kind) => return Err(self.fail(kind, output)),
            }
        }
        self.at_start = false;
        Ok(output)
    }

    pub(crate) fn finish(&mut self) -> Result<Vec<u8>, GeminiArrayEncodeError> {
        match self.state {
            State::Closed => return Ok(Vec::new()),
            State::Failed => {
                return Err(self.fail(GeminiArrayEncodeErrorKind::AlreadyFailed, Vec::new()));
            }
            State::Open => {}
        }
        if !self.pending.iter().all(u8::is_ascii_whitespace) {
            return Err(self.fail(GeminiArrayEncodeErrorKind::IncompleteEvent, Vec::new()));
        }
        self.pending.clear();
        self.line_start = 0;
        self.state = State::Closed;
        Ok(if self.wrote_any {
            b"]".to_vec()
        } else {
            b"[]".to_vec()
        })
    }

    pub(crate) fn finish_error(
        &mut self,
        error: &Value,
    ) -> Result<Vec<u8>, GeminiArrayEncodeError> {
        if self.state == State::Closed {
            return Ok(Vec::new());
        }
        if !error.is_object() || !error.get("error").is_some_and(Value::is_object) {
            return Err(self.fail(GeminiArrayEncodeErrorKind::InvalidErrorObject, Vec::new()));
        }
        self.pending.clear();
        self.line_start = 0;
        let mut output = Vec::new();
        if let Err(kind) = self.append(error, &mut output) {
            return Err(self.fail(kind, output));
        }
        Ok(output)
    }
}

#[cfg(test)]
#[path = "tests/array_encoder.rs"]
mod tests;

impl crate::common::contracts::stream::DownstreamStreamEncoder for GeminiArrayEncoder {
    fn content_type(&self) -> &'static str {
        "application/json"
    }
    fn is_closed(&self) -> bool {
        self.state == State::Closed
    }
    fn push(
        &mut self,
        chunk: &[u8],
    ) -> Result<Vec<u8>, crate::common::contracts::stream::StreamEncodeFailure> {
        GeminiArrayEncoder::push(self, chunk).map_err(|error| {
            crate::common::contracts::stream::StreamEncodeFailure {
                reason: error.kind.reason(),
                encoded_prefix: error.encoded_prefix,
            }
        })
    }
    fn finish(&mut self) -> Result<Vec<u8>, crate::common::contracts::stream::StreamEncodeFailure> {
        GeminiArrayEncoder::finish(self).map_err(|error| {
            crate::common::contracts::stream::StreamEncodeFailure {
                reason: error.kind.reason(),
                encoded_prefix: error.encoded_prefix,
            }
        })
    }
    fn finish_error(&mut self, error: &Value) -> Vec<u8> {
        GeminiArrayEncoder::finish_error(self, error)
            .expect("renderer supplies a public error object")
    }
}

#[cfg(test)]
mod closed_contract_tests {
    use super::*;
    use crate::common::contracts::stream::DownstreamStreamEncoder;

    #[test]
    fn encoder_closed_contract_changes_only_on_error_or_finish() {
        let mut encoder = GeminiArrayEncoder::default();
        assert!(!encoder.is_closed());
        encoder
            .push(b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n")
            .unwrap();
        assert!(!encoder.is_closed());
        encoder
            .push(b"data: {\"usageMetadata\":{\"promptTokenCount\":20}}\n\n")
            .unwrap();
        assert!(!encoder.is_closed());
        encoder.finish().unwrap();
        assert!(encoder.is_closed());
        let mut encoder = GeminiArrayEncoder::default();
        encoder
            .push(b"data: {\"error\":{\"code\":503,\"status\":\"UNAVAILABLE\"}}\n\n")
            .unwrap();
        assert!(encoder.is_closed());
    }
}
