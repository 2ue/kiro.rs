use std::borrow::Cow;

use serde::Deserialize;
use serde_json::value::RawValue;

/// A tool response continues the preceding user instruction. It does not
/// replace that instruction for current-user content screening. A mixed
/// message, empty user message, or media-only user message remains a new turn.
pub(super) fn is_tool_result_only(content: &RawValue) -> bool {
    #[derive(Deserialize)]
    struct Kind<'a> {
        #[serde(rename = "type", borrow)]
        kind: Cow<'a, str>,
    }

    if !content.get().trim_start().starts_with('[') {
        return false;
    }
    serde_json::from_str::<Vec<Kind<'_>>>(content.get())
        .is_ok_and(|blocks| !blocks.is_empty() && blocks.iter().all(|b| b.kind == "tool_result"))
}
