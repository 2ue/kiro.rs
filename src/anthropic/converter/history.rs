//! Conversation history construction for Anthropic -> Kiro conversion.

use std::collections::{HashMap, HashSet};

use crate::anthropic::types::{ContentBlock, Message as AnthropicMessage, MessagesRequest};
use crate::kiro::model::requests::conversation::{
    AssistantMessage, HistoryAssistantMessage, HistoryUserMessage, Message, ReasoningContent,
    UserInputMessageContext, UserMessage,
};
use crate::kiro::model::requests::tool::ToolUseEntry;
use crate::model::config::{CompatProfile, InjectionId};
use crate::model::prompt_injection::TextKey;
use crate::model::prompt_injection::catalog::THINKING_OUTPUT_POLICY;

use super::content::{
    SeenHistoryImages, UserImageMode, normalize_tool_use_input, process_message_content_with_dedup,
    render_server_tool_block, sanitize_tool_use_id,
};
use super::thinking::{generate_thinking_prefix_for_model, has_thinking_tags};
use super::tools::{generate_tool_choice_prefix, map_tool_name, request_declares_write_or_edit};
use super::{
    ConversionError, ConverterOptions, EMPTY_USER_CONTENT_PLACEHOLDER, ProxyWarnings,
    TOOL_RESULTS_PROVIDED_PLACEHOLDER,
};
use crate::anthropic::signature::is_synthetic_thinking_signature;
use crate::anthropic::transcript_sanitizer::ToolTranscriptSanitizer;

/// 构建历史消息
///
/// # Arguments
/// * `req` - 原始请求，用于读取 `system`、`thinking` 等配置字段
/// * `messages` - 经过 prefill 预处理的消息切片，末尾必定是 user 消息。
///   注意：该切片与 `req.messages` 可能不同（prefill 时会截断末尾的 assistant 消息），
///   调用方应始终使用此参数而非 `req.messages`。
/// * `model_id` - 已映射的 Kiro 模型 ID
pub(super) fn build_history(
    req: &MessagesRequest,
    messages: &[AnthropicMessage],
    model_id: &str,
    tool_name_map: &mut HashMap<String, String>,
    warnings: &mut ProxyWarnings,
    applied_injections: &mut Vec<InjectionId>,
    options: ConverterOptions,
) -> Result<Vec<Message>, ConversionError> {
    let mut history = Vec::new();
    // 打开历史图片去重时，整段历史共用一个集合：同一张图片只发第一次。
    let mut seen_images = options
        .conversion
        .history_image_dedup
        .is_enabled()
        .then(SeenHistoryImages::new);
    let mut known_tool_names = req
        .tools
        .iter()
        .flatten()
        .map(|tool| tool.name.clone())
        .collect::<HashSet<_>>();
    known_tool_names.extend(tool_name_map.keys().cloned());
    known_tool_names.extend(tool_name_map.values().cloned());
    for message in messages {
        let Some(blocks) = message.content.as_array() else {
            continue;
        };
        known_tool_names.extend(blocks.iter().filter_map(|block| {
            (block.get("type").and_then(|value| value.as_str()) == Some("tool_use"))
                .then(|| block.get("name").and_then(|value| value.as_str()))
                .flatten()
                .map(str::to_string)
        }));
    }

    // 生成thinking前缀（如果需要）
    let thinking_prefix = if options.inject_thinking_prefix() {
        generate_thinking_prefix_for_model(req, model_id, options.clone())?
    } else {
        None
    };
    let tool_choice_prefix = generate_tool_choice_prefix(req, tool_name_map, options.clone());
    let record_prefixes = |applied: &mut Vec<InjectionId>| {
        if let Some(prefix) = &thinking_prefix {
            applied.push(InjectionId::ThinkingControls);
            if prefix.contains(THINKING_OUTPUT_POLICY) {
                applied.push(InjectionId::ThinkingOutputPolicy);
            }
        }
        if tool_choice_prefix.is_some() {
            applied.push(InjectionId::ToolChoicePrefix);
        }
    };

    // 1. 处理系统消息
    //
    // inline 模式下 system 由调用方并进第一条用户消息，这里不折叠：折叠会往历史里塞一条
    // assistant 从未产出过的确认语，输入结构因此偏离原厂请求。该模式下代理前缀也不注入，
    // 因为归因纯净档本来就把它们全关了。
    let system_folded_inline = matches!(
        options.conversion.system_fold,
        crate::model::config::SystemFoldMode::Inline
    );
    if system_folded_inline {
        // 交给 converter 前置。
    } else if let Some(ref system) = req.system {
        let system_content: String = system
            .iter()
            .map(|s| s.text.clone())
            .collect::<Vec<_>>()
            .join("\n");

        if !system_content.is_empty() {
            // 分块写入策略只在请求声明了 Write 或 Edit 工具时追加；没有这两个工具时它没有作用对象。
            let chunked_policy = (options.allows(InjectionId::ChunkedWritePolicy)
                && request_declares_write_or_edit(req))
            .then(|| options.injections.text(TextKey::ChunkedWritePolicy).trim())
            .filter(|policy| !policy.is_empty());
            let system_content = if let Some(policy) = chunked_policy {
                applied_injections.push(InjectionId::ChunkedWritePolicy);
                format!("{}\n{}", system_content, policy)
            } else {
                system_content
            };

            let system_content = if let Some(ref prefix) = tool_choice_prefix {
                format!("{}\n{}", prefix, system_content)
            } else {
                system_content
            };

            // 注入thinking标签到系统消息最前面（如果需要且不存在）
            let mut thinking_injected = false;
            let final_content = if let Some(ref prefix) = thinking_prefix {
                if !has_thinking_tags(&system_content) {
                    thinking_injected = true;
                    format!("{}\n{}", prefix, system_content)
                } else {
                    system_content
                }
            } else {
                system_content
            };
            if thinking_injected {
                record_prefixes(applied_injections);
            } else if tool_choice_prefix.is_some() {
                applied_injections.push(InjectionId::ToolChoicePrefix);
            }

            // 系统消息作为 user + assistant 配对
            let user_msg = HistoryUserMessage::new(final_content, model_id);
            history.push(Message::User(user_msg));

            let assistant_msg = HistoryAssistantMessage::new("I will follow these instructions.");
            history.push(Message::Assistant(assistant_msg));
        }
    } else {
        let mut synthetic_prefixes = Vec::new();
        if let Some(prefix) = thinking_prefix.clone() {
            synthetic_prefixes.push(prefix);
        }
        if let Some(prefix) = tool_choice_prefix.clone() {
            synthetic_prefixes.push(prefix);
        }

        if !synthetic_prefixes.is_empty() {
            record_prefixes(applied_injections);
            // 没有系统消息但有控制配置，插入新的系统消息
            let user_msg = HistoryUserMessage::new(synthetic_prefixes.join("\n"), model_id);
            history.push(Message::User(user_msg));

            let assistant_msg = HistoryAssistantMessage::new("I will follow these instructions.");
            history.push(Message::Assistant(assistant_msg));
        }
    }

    // 2. 处理常规消息历史
    // 最后一条消息作为 currentMessage，不加入历史
    // 经过 prefill 预处理后，messages 末尾必定是 user，故直接截掉最后一条即可
    let history_end_index = messages.len().saturating_sub(1);

    // 收集并配对消息
    let mut user_buffer: Vec<&AnthropicMessage> = Vec::new();
    let mut assistant_buffer: Vec<&AnthropicMessage> = Vec::new();

    for i in 0..history_end_index {
        let msg = &messages[i];

        if msg.role == "user" {
            // 先处理累积的 assistant 消息
            if !assistant_buffer.is_empty() {
                let merged = merge_assistant_messages_with_known_tools(
                    &assistant_buffer,
                    tool_name_map,
                    &known_tool_names,
                    warnings,
                    options.clone(),
                )?;
                history.push(Message::Assistant(merged));
                assistant_buffer.clear();
            }
            user_buffer.push(msg);
        } else if msg.role == "assistant" {
            // 先处理累积的 user 消息
            if !user_buffer.is_empty() {
                let merged_user =
                    merge_user_messages_with_dedup(&user_buffer, model_id, seen_images.as_mut())?;
                history.push(Message::User(merged_user));
                user_buffer.clear();
            } else if assistant_buffer.is_empty()
                && !matches!(history.last(), Some(Message::User(_)))
            {
                // The conversation starts with an assistant turn (for example a client-side
                // greeting). Kiro history must alternate starting with a user turn, so keep the
                // assistant content behind a placeholder user turn instead of dropping it.
                history.push(Message::User(HistoryUserMessage::new(
                    EMPTY_USER_CONTENT_PLACEHOLDER,
                    model_id,
                )));
            }
            // 累积 assistant 消息（支持连续多条）
            assistant_buffer.push(msg);
        }
    }

    // 处理末尾累积的 assistant 消息
    if !assistant_buffer.is_empty() {
        let merged = merge_assistant_messages_with_known_tools(
            &assistant_buffer,
            tool_name_map,
            &known_tool_names,
            warnings,
            options.clone(),
        )?;
        history.push(Message::Assistant(merged));
    }

    // 处理结尾的孤立 user 消息
    if !user_buffer.is_empty() {
        let merged_user =
            merge_user_messages_with_dedup(&user_buffer, model_id, seen_images.as_mut())?;
        history.push(Message::User(merged_user));

        // 自动配对一个 "OK" 的 assistant 响应
        let auto_assistant = HistoryAssistantMessage::new("OK");
        history.push(Message::Assistant(auto_assistant));
    }

    Ok(history)
}

/// 合并多个 user 消息；`seen_images` 为 `Some` 时对历史图片去重。
fn merge_user_messages_with_dedup(
    messages: &[&AnthropicMessage],
    model_id: &str,
    mut seen_images: Option<&mut SeenHistoryImages>,
) -> Result<HistoryUserMessage, ConversionError> {
    let mut content_parts = Vec::new();
    let mut all_images = Vec::new();
    let mut all_tool_results = Vec::new();

    for msg in messages {
        let (text, images, tool_results) = process_message_content_with_dedup(
            &msg.content,
            UserImageMode::History,
            seen_images.as_deref_mut(),
        )?;
        if !text.is_empty() {
            content_parts.push(text);
        }
        all_images.extend(images);
        all_tool_results.extend(tool_results);
    }

    let mut content = content_parts.join("\n");
    if content.trim().is_empty() {
        // Kiro rejects empty user content. History turns get the same placeholders as the
        // current message, including image-only turns such as a pasted screenshot.
        content = if all_tool_results.is_empty() {
            EMPTY_USER_CONTENT_PLACEHOLDER.to_string()
        } else {
            TOOL_RESULTS_PROVIDED_PLACEHOLDER.to_string()
        };
    }
    // 保留文本内容，即使有工具结果也不丢弃用户文本
    let mut user_msg = UserMessage::new(&content, model_id);

    if !all_images.is_empty() {
        user_msg = user_msg.with_images(all_images);
    }
    if !all_tool_results.is_empty() {
        let mut ctx = UserInputMessageContext::new();
        ctx = ctx.with_tool_results(all_tool_results);
        user_msg = user_msg.with_context(ctx);
    }

    Ok(HistoryUserMessage {
        user_input_message: user_msg,
    })
}

/// 转换 assistant 消息
#[cfg(test)]
pub(super) fn convert_assistant_message(
    msg: &AnthropicMessage,
    tool_name_map: &mut HashMap<String, String>,
    options: ConverterOptions,
) -> Result<HistoryAssistantMessage, ConversionError> {
    let mut known_tool_names = tool_name_map.keys().cloned().collect::<HashSet<_>>();
    known_tool_names.extend(tool_name_map.values().cloned());
    let mut warnings = ProxyWarnings::default();
    convert_assistant_message_with_known_tools(
        msg,
        tool_name_map,
        &known_tool_names,
        &mut warnings,
        options,
    )
}

fn convert_assistant_message_with_known_tools(
    msg: &AnthropicMessage,
    tool_name_map: &mut HashMap<String, String>,
    known_tool_names: &HashSet<String>,
    warnings: &mut ProxyWarnings,
    options: ConverterOptions,
) -> Result<HistoryAssistantMessage, ConversionError> {
    // Kiro accepts one reasoningContent union value per assistant history item, while the
    // Claude Code protocol allows several thinking/redacted_thinking blocks (for example
    // interleaved thinking between tool calls). Collect every Kiro-native block with the number
    // of tool_use blocks seen before it, then keep exactly one below.
    let mut native_candidates: Vec<(ReasoningContent, usize)> = Vec::new();
    let mut text_content = String::new();
    let mut tool_uses = Vec::new();
    let mut sanitizer = (options.compat_profile != CompatProfile::AnthropicStrict)
        .then(|| ToolTranscriptSanitizer::new(known_tool_names.iter().cloned()));

    match &msg.content {
        serde_json::Value::String(s) => {
            if let Some(sanitizer) = sanitizer.as_mut() {
                text_content.push_str(&sanitizer.push(s));
            } else {
                text_content.push_str(s);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                if item.get("type").and_then(serde_json::Value::as_str) == Some("redacted_thinking")
                {
                    let data = item
                        .get("data")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            ConversionError::UnsupportedContent(
                                "assistant redacted_thinking.data must be a JSON string"
                                    .to_string(),
                            )
                        })?;
                    native_candidates
                        .push((ReasoningContent::redacted_content(data), tool_uses.len()));
                    continue;
                }
                if let Some(rendered) = render_server_tool_block(item) {
                    // Kiro has no server-tool block; keep the replayed search context as text.
                    if !text_content.is_empty() && !text_content.ends_with('\n') {
                        text_content.push_str("\n\n");
                    }
                    text_content.push_str(&rendered);
                    text_content.push_str("\n\n");
                    continue;
                }
                if let Ok(block) = serde_json::from_value::<ContentBlock>(item.clone()) {
                    match block.block_type.as_str() {
                        "thinking" => {
                            let thinking = block.thinking.ok_or_else(|| {
                                ConversionError::UnsupportedContent(
                                    "assistant thinking block is missing thinking text".to_string(),
                                )
                            })?;
                            // Unsigned and proxy-signed blocks cannot be replayed as upstream
                            // reasoning. Reclassifying them as visible text changes their meaning.
                            if let Some(signature) =
                                block.signature.filter(|signature| !signature.is_empty())
                                && !is_synthetic_thinking_signature(&signature)
                            {
                                native_candidates.push((
                                    ReasoningContent::reasoning_text(thinking, signature),
                                    tool_uses.len(),
                                ));
                            }
                        }
                        "redacted_thinking" => {
                            let data = block.data.ok_or_else(|| {
                                ConversionError::UnsupportedContent(
                                    "assistant redacted_thinking block is missing data".to_string(),
                                )
                            })?;
                            native_candidates
                                .push((ReasoningContent::redacted_content(data), tool_uses.len()));
                        }
                        "text" => {
                            if let Some(text) = block.text.filter(|text| !text.is_empty()) {
                                // Kiro 每条 assistant 历史只有一个 content 字符串；相邻 text 块之间
                                // 补一个换行，避免 "First." + "Second." 被拼成 "First.Second."。
                                // sanitizer 仍暂存疑似 transcript 片段时不插入分隔符，保证跨块拆开的
                                // 内部 transcript 依旧能被识别（此时 text_content 也还不完整）。
                                let separator = !text.starts_with('\n')
                                    && !text_content.is_empty()
                                    && !text_content.ends_with('\n')
                                    && sanitizer
                                        .as_ref()
                                        .is_none_or(|sanitizer| !sanitizer.has_pending_text());
                                let text = if separator { format!("\n{text}") } else { text };
                                if let Some(sanitizer) = sanitizer.as_mut() {
                                    text_content.push_str(&sanitizer.push(&text));
                                } else {
                                    text_content.push_str(&text);
                                }
                            }
                        }
                        "tool_use" => {
                            if let Some(sanitizer) = sanitizer.as_mut() {
                                text_content.push_str(&sanitizer.structured_tool_boundary());
                            }
                            if let (Some(id), Some(name)) = (
                                block.id.as_deref().and_then(sanitize_tool_use_id),
                                block
                                    .name
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|name| !name.is_empty()),
                            ) {
                                let input = normalize_tool_use_input(
                                    block.input.unwrap_or(serde_json::json!({})),
                                );
                                let mapped_name =
                                    map_tool_name(name, tool_name_map, options.clone());
                                tool_uses
                                    .push(ToolUseEntry::new(id, mapped_name).with_input(input));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }

    if let Some(mut sanitizer) = sanitizer {
        text_content.push_str(&sanitizer.finish());
        if sanitizer.suppressed_blocks() > 0 {
            warnings.sanitized_assistant_history_leaks = warnings
                .sanitized_assistant_history_leaks
                .saturating_add(sanitizer.suppressed_blocks());
            warnings.sanitized_assistant_history_leak_chars = warnings
                .sanitized_assistant_history_leak_chars
                .saturating_add(sanitizer.suppressed_chars().min(u32::MAX as usize) as u32);
            tracing::warn!(
                suppressed_blocks = sanitizer.suppressed_blocks(),
                suppressed_chars = sanitizer.suppressed_chars(),
                suppressed_kinds = ?sanitizer.matched_kinds(),
                "sanitized internal tool transcript from assistant history"
            );
        }
    }

    let native_reasoning_content = select_native_reasoning(native_candidates, tool_uses.len());
    // Kiro requires non-empty content even when history only carries reasoning or tools.
    let final_content = if text_content.is_empty() {
        " ".to_string()
    } else {
        text_content
    };

    let mut assistant = AssistantMessage::new(final_content);
    if !tool_uses.is_empty() {
        assistant = assistant.with_tool_uses(tool_uses);
    }
    if let Some(reasoning_content) = native_reasoning_content {
        assistant = assistant.with_reasoning_content(reasoning_content);
    }

    Ok(HistoryAssistantMessage {
        assistant_response_message: assistant,
    })
}

/// Picks the single reasoning value Kiro can carry for one assistant history item: the last
/// native block that precedes the final tool_use (the reasoning behind the tool calls being
/// continued), or the last native block when none precedes a tool_use. Signatures are Kiro-native
/// and passed through unchanged; the other blocks are omitted, never merged or rewritten.
fn select_native_reasoning(
    candidates: Vec<(ReasoningContent, usize)>,
    total_tool_uses: usize,
) -> Option<ReasoningContent> {
    let candidate_count = candidates.len();
    let selected_index = candidates
        .iter()
        .rposition(|(_, tools_before)| *tools_before < total_tool_uses)
        .or_else(|| candidate_count.checked_sub(1))?;
    if candidate_count > 1 {
        tracing::warn!(
            native_reasoning_blocks = candidate_count,
            selected_index,
            "assistant history carried several Kiro-native reasoning blocks; kept one"
        );
    }
    candidates
        .into_iter()
        .nth(selected_index)
        .map(|(reasoning, _)| reasoning)
}

fn set_native_reasoning_content(
    current: &mut Option<ReasoningContent>,
    next: ReasoningContent,
) -> Result<(), ConversionError> {
    if current.is_some() {
        return Err(ConversionError::UnsupportedContent(
            "assistant history contains multiple or mixed native reasoning blocks; only one reasoning block per assistant message is supported"
                .to_string(),
        ));
    }
    *current = Some(next);
    Ok(())
}

/// 合并多个连续的 assistant 消息为一条
/// 用于处理网络不稳定时产生的连续 assistant 消息（Issue #79）
#[cfg(test)]
pub(super) fn merge_assistant_messages(
    messages: &[&AnthropicMessage],
    tool_name_map: &mut HashMap<String, String>,
    options: ConverterOptions,
) -> Result<HistoryAssistantMessage, ConversionError> {
    let mut known_tool_names = tool_name_map.keys().cloned().collect::<HashSet<_>>();
    known_tool_names.extend(tool_name_map.values().cloned());
    let mut warnings = ProxyWarnings::default();
    merge_assistant_messages_with_known_tools(
        messages,
        tool_name_map,
        &known_tool_names,
        &mut warnings,
        options,
    )
}

fn merge_assistant_messages_with_known_tools(
    messages: &[&AnthropicMessage],
    tool_name_map: &mut HashMap<String, String>,
    known_tool_names: &HashSet<String>,
    warnings: &mut ProxyWarnings,
    options: ConverterOptions,
) -> Result<HistoryAssistantMessage, ConversionError> {
    assert!(!messages.is_empty());
    let mut all_tool_uses: Vec<ToolUseEntry> = Vec::new();
    let mut native_reasoning_content = None;
    let mut content_parts = Vec::new();
    let mut sequence_known_tool_names = known_tool_names.clone();
    for message in messages {
        if let Some(blocks) = message.content.as_array() {
            sequence_known_tool_names.extend(blocks.iter().filter_map(|block| {
                (block.get("type").and_then(|value| value.as_str()) == Some("tool_use"))
                    .then(|| block.get("name").and_then(|value| value.as_str()))
                    .flatten()
                    .map(str::to_string)
            }));
        }
    }
    for msg in messages {
        let converted = convert_assistant_message_with_known_tools(
            msg,
            tool_name_map,
            &sequence_known_tool_names,
            warnings,
            options.clone(),
        )?;
        let am = converted.assistant_response_message;
        if !am.content.trim().is_empty() {
            content_parts.push(am.content);
        }
        if let Some(tus) = am.tool_uses {
            all_tool_uses.extend(tus);
        }
        if let Some(reasoning_content) = am.reasoning_content {
            set_native_reasoning_content(&mut native_reasoning_content, reasoning_content).map_err(
                |_| {
                    ConversionError::UnsupportedContent(
                        "consecutive assistant messages contain multiple native reasoning blocks and cannot be merged losslessly"
                            .to_string(),
                    )
                },
            )?;
        }
    }

    // A Kiro assistant history item flattens every Anthropic visible text block into one string and
    // joins consecutive assistant messages with two newlines. Scan that reconstructed visible text
    // as a second line of defence: source block boundaries can otherwise hide a scaffold that only
    // becomes complete after flattening or joining. Native reasoning stays outside this text path.
    let content = if options.compat_profile == CompatProfile::AnthropicStrict {
        content_parts.join("\n\n")
    } else {
        let mut final_known_tool_names = sequence_known_tool_names;
        final_known_tool_names.extend(tool_name_map.keys().cloned());
        final_known_tool_names.extend(tool_name_map.values().cloned());
        let final_known_tool_names = final_known_tool_names.into_iter().collect::<Vec<_>>();
        let mut sanitizer = ToolTranscriptSanitizer::new(final_known_tool_names.iter().cloned());
        let mut sanitized = String::new();
        for (index, part) in content_parts.into_iter().enumerate() {
            if index > 0 {
                sanitized.push_str(&sanitizer.push("\n\n"));
            }
            sanitized.push_str(&sanitizer.push(&part));
        }
        sanitized.push_str(&sanitizer.finish());
        let suppressed_blocks = sanitizer.suppressed_blocks();
        let suppressed_chars = sanitizer.suppressed_chars();
        let suppressed_kinds = sanitizer.matched_kinds();
        if suppressed_blocks > 0 {
            warnings.sanitized_assistant_history_leaks = warnings
                .sanitized_assistant_history_leaks
                .saturating_add(suppressed_blocks);
            warnings.sanitized_assistant_history_leak_chars = warnings
                .sanitized_assistant_history_leak_chars
                .saturating_add(suppressed_chars.min(u32::MAX as usize) as u32);
            tracing::warn!(
                suppressed_blocks,
                suppressed_chars,
                suppressed_kinds = ?suppressed_kinds,
                "sanitized internal tool transcript reconstructed while merging assistant history"
            );
        }
        sanitized
    };
    let content = if content.trim().is_empty() {
        " ".to_string()
    } else {
        content
    };

    let mut assistant = AssistantMessage::new(content);
    if !all_tool_uses.is_empty() {
        assistant = assistant.with_tool_uses(all_tool_uses);
    }
    if let Some(reasoning_content) = native_reasoning_content {
        assistant = assistant.with_reasoning_content(reasoning_content);
    }
    Ok(HistoryAssistantMessage {
        assistant_response_message: assistant,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::anthropic::converter::{ConverterOptions, ProxyWarnings};
    use crate::anthropic::types::MessagesRequest;
    use crate::kiro::model::requests::conversation::Message as KiroMessage;
    use crate::model::config::CompatProfile;

    fn captured_cli_tool_history() -> MessagesRequest {
        let mut messages = vec![json!({
            "role": "user",
            "content": "帮我创建一个 test-golang 项目写几个算法"
        })];

        for round in 1..=10 {
            let tool_id = format!("toolu_capture_{round}");
            let mut assistant_content = Vec::new();
            if round == 1 {
                assistant_content.push(json!({
                    "type": "thinking",
                    "thinking": "先建立项目骨架，再逐步写入算法。",
                    "signature": "opaque-capture-signature"
                }));
            }
            assistant_content.push(json!({
                "type": "text",
                "text": format!("继续处理第 {round} 个文件。")
            }));
            assistant_content.push(json!({
                "type": "tool_use",
                "id": tool_id,
                "name": "Bash",
                "input": {"command": format!("printf round-{round}")}
            }));
            messages.push(json!({
                "role": "assistant",
                "content": assistant_content
            }));
            messages.push(json!({
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": tool_id,
                    "content": format!("round-{round} completed")
                }]
            }));
        }

        serde_json::from_value(json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64000,
            "stream": true,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "medium"},
            "tools": [{
                "name": "Bash",
                "description": "run a shell command",
                "input_schema": {"type": "object"}
            }],
            "messages": messages
        }))
        .expect("captured Claude Code history fixture")
    }

    #[test]
    fn captured_cli_twenty_one_message_tool_history_keeps_pairs_and_reasoning() {
        let request = captured_cli_tool_history();
        assert_eq!(request.messages.len(), 21);

        let mut tool_name_map = HashMap::new();
        let mut warnings = ProxyWarnings::default();
        let mut applied_injections = Vec::new();
        let options = ConverterOptions {
            compat_profile: CompatProfile::AnthropicStrict,
            injections: crate::model::prompt_injection::ResolvedInjections::all_off(),
            ..ConverterOptions::default()
        };
        let history = build_history(
            &request,
            &request.messages,
            "claude-opus-5-5",
            &mut tool_name_map,
            &mut warnings,
            &mut applied_injections,
            options,
        )
        .expect("captured history should convert");

        assert_eq!(history.len(), 20, "the final tool result is current input");
        let mut assistant_tool_uses = Vec::new();
        let mut user_tool_results = Vec::new();
        let mut assistant_count = 0;
        let mut user_count = 0;
        for message in &history {
            match message {
                KiroMessage::Assistant(assistant) => {
                    assistant_count += 1;
                    let uses = assistant
                        .assistant_response_message
                        .tool_uses
                        .as_ref()
                        .expect("every captured assistant turn calls Bash");
                    assert_eq!(uses.len(), 1);
                    assistant_tool_uses.push(uses[0].tool_use_id.clone());
                    assert_eq!(uses[0].name, "Bash");
                    assert!(uses[0].input["command"].is_string());
                    if assistant_count == 1 {
                        assert!(
                            assistant
                                .assistant_response_message
                                .reasoning_content
                                .is_some(),
                            "the first captured turn carries signed thinking"
                        );
                    }
                }
                KiroMessage::User(user) => {
                    user_count += 1;
                    let results = &user
                        .user_input_message
                        .user_input_message_context
                        .tool_results;
                    if !results.is_empty() {
                        assert_eq!(results.len(), 1);
                        user_tool_results.push(results[0].tool_use_id.clone());
                    }
                }
            }
        }

        assert_eq!(assistant_count, 10);
        assert_eq!(user_count, 10);
        assert_eq!(assistant_tool_uses.len(), 10);
        assert_eq!(user_tool_results.len(), 9);
        assert_eq!(
            assistant_tool_uses,
            (1..=10)
                .map(|round| format!("toolu_capture_{round}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            user_tool_results,
            (1..=9)
                .map(|round| format!("toolu_capture_{round}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(warnings, ProxyWarnings::default());
    }
}
