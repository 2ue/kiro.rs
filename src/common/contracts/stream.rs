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
