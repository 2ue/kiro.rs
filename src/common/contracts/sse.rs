use std::ops::Range;
use std::sync::Arc;

use bytes::Bytes;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseRewriteStyle {
    PreserveWhitespace,
    FixedSpace,
}

#[derive(Debug, Clone)]
pub struct SseDataLine {
    pub data_range: Range<usize>,
    pub leading_whitespace_range: Range<usize>,
    pub value: Option<Value>,
    pub rewrite_style: Option<SseRewriteStyle>,
}

#[derive(Debug, Clone)]
pub struct SseLine {
    pub original_range: Range<usize>,
    pub body_range: Range<usize>,
    pub ending_range: Range<usize>,
    pub data: Option<SseDataLine>,
    pub dropped: bool,
}

#[derive(Debug, Clone)]
pub enum SseJoinedValue {
    None,
    Pending,
    Line(usize),
    Separate(Option<Value>),
}

#[derive(Debug, Clone)]
pub struct SseLossyDiagnostics {
    pub line_values: Vec<Option<Value>>,
    pub json_parse_errors: u64,
}

#[derive(Debug, Clone)]
pub struct ParsedSseEvent {
    pub original: Bytes,
    pub lines: Vec<SseLine>,
    pub joined: SseJoinedValue,
    pub event_name_range: Option<Range<usize>>,
    pub valid_utf8: bool,
    pub lossy_diagnostics: Option<Arc<SseLossyDiagnostics>>,
    pub dirty: bool,
    pub rendered: Option<Bytes>,
    #[cfg(test)]
    pub json_parse_count: usize,
}

impl ParsedSseEvent {
    pub fn data_values(&self) -> impl Iterator<Item = (usize, &Value)> {
        self.lines.iter().enumerate().filter_map(|(index, line)| {
            (!line.dropped)
                .then_some(line.data.as_ref()?.value.as_ref())
                .flatten()
                .map(|value| (index, value))
        })
    }

    pub fn line_value(&self, index: usize) -> Option<&Value> {
        let line = self.lines.get(index)?;
        (!line.dropped)
            .then_some(line.data.as_ref()?.value.as_ref())
            .flatten()
    }

    pub fn joined_value(&self) -> Option<&Value> {
        match &self.joined {
            SseJoinedValue::None | SseJoinedValue::Pending => None,
            SseJoinedValue::Line(index) => self.line_value(*index),
            SseJoinedValue::Separate(value) => value.as_ref(),
        }
    }

    pub fn event_name(&self) -> Option<&str> {
        let range = self.event_name_range.as_ref()?;
        std::str::from_utf8(&self.original[range.clone()]).ok()
    }
}
