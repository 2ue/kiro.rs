//! 历史净化的旧路径桥；协议实现归 Claude 适配器。

pub(crate) use crate::platform::claude::features::history_sanitize::{
    RESPONSE_PROTOCOL_CONTAMINATION_DETAIL, ToolTranscriptSanitizer,
    collect_known_tool_names_from_request, sanitize_request_history_value,
    sanitize_response_content,
};
