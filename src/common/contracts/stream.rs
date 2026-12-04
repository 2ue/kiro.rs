use serde_json::Value;

#[derive(Debug, Clone, Copy)]
pub struct ParsedStreamEvent<'a> {
    pub explicit_event_name: Option<&'a str>,
    pub explicit_error_event: bool,
    pub value: Option<&'a Value>,
    pub done: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamEventSemantics {
    pub has_first_output: bool,
    pub is_terminal: bool,
    pub is_error: bool,
    pub commits_pre_output: bool,
    pub estimated_output_tokens: i32,
}

// common/contracts/stream.rs 追加；中立默认由platform默认identity。
pub(crate) struct StreamEncodeFailure {
    pub(crate) reason: &'static str,
    pub(crate) encoded_prefix: Vec<u8>,
}
pub(crate) trait DownstreamStreamEncoder: Send {
    fn content_type(&self) -> &'static str;
    fn is_closed(&self) -> bool {
        false
    }
    fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>, StreamEncodeFailure>;
    fn finish(&mut self) -> Result<Vec<u8>, StreamEncodeFailure>;
    fn finish_error(&mut self, public_error: &serde_json::Value) -> Vec<u8>;
}
