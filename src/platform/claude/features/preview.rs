//! Claude 注入预览：合成原协议请求并运行原注入算法。

use serde_json::{Value, json};

use crate::common::contracts::preview::{
    PreviewLanguage, PreviewThinking, PreviewToolChoice, PromptInjectionPreviewInput,
    PromptInjectionPreviewResult,
};
use crate::config::ResolvedInjections;

use super::super::types::MessagesRequest;

/// 合成请求的固定内容。用户文字用英文，避免语言识别把它当成语言信号。
const PREVIEW_SYSTEM: &str = "You are a coding assistant.";
const PREVIEW_DECLARED_LANGUAGE: &str = "\n# Language\nAlways respond in Chinese.";
const PREVIEW_USER_TEXT: &str = "Please update the file.";

pub(crate) fn preview_payload(req: &PromptInjectionPreviewInput) -> MessagesRequest {
    let mut tools = vec![json!({
        "name": "Read",
        "description": "Reads a file from the local filesystem.",
        "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}}, "required": ["file_path"]}
    })];
    if req.with_write_edit {
        tools.push(json!({
            "name": "Write",
            "description": "Writes a file to the local filesystem.",
            "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}, "content": {"type": "string"}}, "required": ["file_path", "content"]}
        }));
        tools.push(json!({
            "name": "Edit",
            "description": "Performs exact string replacements in files.",
            "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}, "old_string": {"type": "string"}, "new_string": {"type": "string"}}, "required": ["file_path", "old_string", "new_string"]}
        }));
    }
    let mut tool_choice = match req.tool_choice {
        PreviewToolChoice::Auto => json!({"type": "auto"}),
        PreviewToolChoice::Any => json!({"type": "any"}),
        PreviewToolChoice::Tool => json!({"type": "tool", "name": "Read"}),
        PreviewToolChoice::None => json!({"type": "none"}),
    };
    if req.disable_parallel_tool_use && req.tool_choice != PreviewToolChoice::None {
        tool_choice["disable_parallel_tool_use"] = json!(true);
    }
    let system = req.with_system.then(|| {
        let mut text = PREVIEW_SYSTEM.to_string();
        if req.language == PreviewLanguage::Declared {
            text.push_str(PREVIEW_DECLARED_LANGUAGE);
        }
        json!([{"type": "text", "text": text}])
    });
    let thinking = match req.thinking {
        PreviewThinking::Off => Value::Null,
        PreviewThinking::Enabled => json!({"type": "enabled", "budget_tokens": 4096}),
        PreviewThinking::Adaptive => json!({"type": "adaptive"}),
    };
    let mut body = json!({
        "model": req.model,
        "max_tokens": 8192,
        "stream": req.stream,
        "tools": tools,
        "tool_choice": tool_choice,
        "messages": [{"role": "user", "content": PREVIEW_USER_TEXT}],
    });
    if let Some(system) = system {
        body["system"] = system;
    }
    if !thinking.is_null() {
        body["thinking"] = thinking;
    }
    serde_json::from_value(body).expect("preview payload is a valid MessagesRequest")
}

pub(super) fn preview(
    request: &PromptInjectionPreviewInput,
    injections: &ResolvedInjections,
) -> PromptInjectionPreviewResult {
    let mut payload = preview_payload(request);
    let applied = super::prompt_injection::apply_to_messages_request(injections, &mut payload);
    PromptInjectionPreviewResult {
        applied: applied
            .items
            .into_iter()
            .map(|item| item.as_str().to_string())
            .collect(),
        external_system: payload
            .system
            .map(|blocks| blocks.into_iter().map(|block| block.text).collect()),
    }
}
