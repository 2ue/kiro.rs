//! Claude thinking 模型默认与触发规则。

use serde_json::Value;

use crate::config::ThinkingTriggerMode;

use super::super::models::strip_model_compat_suffixes;
use super::super::types::{MessagesRequest, Thinking};

struct ThinkingModelDefaults {
    thinking_type: &'static str,
    budget_tokens: i32,
}

fn claude_public_version(model: &str, family: &str) -> Option<(u32, Option<u32>)> {
    let prefix = format!("claude-{family}-");
    let rest = model.strip_prefix(&prefix)?;
    let major_digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if major_digits.is_empty() {
        return None;
    }
    let major = major_digits.parse().ok()?;
    let rest = &rest[major_digits.len()..];
    if rest.is_empty() {
        return Some((major, None));
    }
    let rest = rest.strip_prefix(['-', '.'])?;
    let minor_digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if minor_digits.is_empty() || minor_digits.len() > 3 {
        return None;
    }
    Some((major, Some(minor_digits.parse().ok()?)))
}

fn model_version_uses_adaptive_thinking(model: &str, family: &str) -> bool {
    claude_public_version(model, family).is_some_and(|(major, minor)| {
        major >= 5 || (major == 4 && minor.is_some_and(|minor| minor >= 6))
    })
}

/// Opus/Sonnet/Haiku/Fable 4.6+ and the opus/sonnet/fable aliases take `thinking: adaptive`;
/// older models need `enabled` with `budget_tokens`.
fn base_model_uses_adaptive_thinking(model_base: &str) -> bool {
    matches!(
        model_base,
        "opus" | "opusplan" | "best" | "default" | "sonnet" | "fable"
    ) || ["opus", "sonnet", "haiku", "fable"]
        .iter()
        .any(|family| model_version_uses_adaptive_thinking(model_base, family))
}

fn thinking_model_defaults(model: &str) -> Option<ThinkingModelDefaults> {
    let (model_base, requested_thinking) = strip_model_compat_suffixes(model);
    if !requested_thinking {
        return None;
    }

    let adaptive = base_model_uses_adaptive_thinking(&model_base);
    Some(ThinkingModelDefaults {
        thinking_type: if adaptive { "adaptive" } else { "enabled" },
        budget_tokens: if adaptive { 0 } else { 20000 },
    })
}

/// 检测模型名是否包含 "thinking" 后缀，若包含则在调用方未显式配置时注入 thinking
///
/// - 调用方已指定 `thinking` 字段：保留原值
/// - 调用方未指定：按模型族注入默认 thinking，确保 `-thinking` 兼容模型有真实 thinking 输出
///   - Opus/Sonnet 4.6+ 和别名只注入 `adaptive`；effort 由目标能力合同决定
///   - 旧模型使用 `enabled` + `budget_tokens`
pub(crate) fn override_thinking_from_model_name(
    payload: &mut MessagesRequest,
) -> Result<(), String> {
    let Some(defaults) = thinking_model_defaults(&payload.model) else {
        return Ok(());
    };

    if payload.thinking.is_none() {
        tracing::info!(
            model = %payload.model,
            thinking_type = defaults.thinking_type,
            "模型名包含 thinking 后缀，注入默认 thinking 配置"
        );
        let budget_tokens = if defaults.thinking_type == "enabled" {
            if payload.max_tokens <= 1_024 {
                return Err(
                    "max_tokens must be greater than 1024 for an enabled thinking model"
                        .to_string(),
                );
            }
            defaults
                .budget_tokens
                .min(payload.max_tokens.saturating_sub(1))
        } else {
            defaults.budget_tokens
        };
        payload.thinking = Some(Thinking {
            thinking_type: defaults.thinking_type.to_string(),
            budget_tokens,
            display: None,
        });
    } else {
        tracing::debug!(
            model = %payload.model,
            "调用方已指定 thinking 配置，保留原值"
        );
    }

    Ok(())
}

pub(crate) fn apply_thinking_trigger_mode(
    payload: &mut MessagesRequest,
    trigger_mode: ThinkingTriggerMode,
) {
    let should_trigger = match trigger_mode {
        ThinkingTriggerMode::Always => true,
        ThinkingTriggerMode::RealRequest => {
            request_has_claude_code_visible_thinking_signal(payload)
        }
        ThinkingTriggerMode::Off => false,
    };
    if !should_trigger {
        return;
    }

    if payload
        .thinking
        .as_ref()
        .is_some_and(|thinking| thinking.thinking_type == "disabled")
    {
        return;
    }

    match payload.thinking.as_mut() {
        Some(thinking) if thinking.is_enabled() => {}
        Some(thinking) => {
            tracing::debug!(
                model = %payload.model,
                thinking_type = %thinking.thinking_type,
                trigger_mode = ?trigger_mode,
                "thinking 触发信号已匹配，但未知 thinking 类型保持原值并拒绝隐式触发"
            );
            return;
        }
        None => {
            payload.thinking = Some(Thinking {
                thinking_type: "adaptive".to_string(),
                budget_tokens: 0,
                display: None,
            });
        }
    }
}

fn request_has_claude_code_visible_thinking_signal(payload: &MessagesRequest) -> bool {
    latest_natural_user_text(payload)
        .as_deref()
        .is_some_and(user_text_has_claude_code_visible_thinking_signal)
}

fn latest_natural_user_text(payload: &MessagesRequest) -> Option<String> {
    payload
        .messages
        .iter()
        .rev()
        .filter(|message| message.role == "user")
        .filter_map(|message| {
            let text = text_from_user_content(&message.content);
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        })
        .next()
}

fn text_from_user_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(text_from_user_content_block)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => text_from_user_content_block(content).unwrap_or_default(),
        _ => String::new(),
    }
}

fn text_from_user_content_block(block: &Value) -> Option<String> {
    let Some(object) = block.as_object() else {
        return block.as_str().map(ToOwned::to_owned);
    };
    if object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|block_type| block_type == "tool_result")
    {
        return None;
    }
    object
        .get("text")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn user_text_has_claude_code_visible_thinking_signal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("requesting deeper reasoning on this turn")
        || lower.contains("reason as thoroughly as the task warrants")
        || contains_ascii_word(&lower, "ultrathink")
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    haystack.match_indices(needle).any(|(start, _)| {
        let before = haystack[..start].chars().next_back();
        let after = haystack[start + needle.len()..].chars().next();
        !before.is_some_and(is_ascii_word_char) && !after.is_some_and(is_ascii_word_char)
    })
}

fn is_ascii_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}
