//! Synthetic thinking prompt controls for Kiro-compatible requests.

use crate::anthropic::model_capabilities::strip_model_1m_suffix;
use crate::anthropic::types::{
    LEGACY_PROMPT_COMPAT_THINKING_EFFORT, MessagesRequest, parse_thinking_effort,
};

use super::model::uses_native_reasoning_fields;
use super::{ConversionError, ConverterOptions};

pub(crate) use crate::model::prompt_injection::catalog::THINKING_OUTPUT_POLICY;

fn legacy_prompt_effort(req: &MessagesRequest) -> Result<&str, ConversionError> {
    let Some(explicit_effort) = req
        .output_config
        .as_ref()
        .and_then(|config| config.effort.as_deref())
    else {
        return Ok(LEGACY_PROMPT_COMPAT_THINKING_EFFORT);
    };
    parse_thinking_effort(explicit_effort).ok_or_else(|| {
        ConversionError::UnsupportedContent(format!(
            "unsupported output_config.effort: {explicit_effort}"
        ))
    })
}

/// 上游模型是否会因"在可见文本中输出推理"的提示而返回空响应。
///
/// 实测 claude-opus-5.5（含 `opus-thinking` 别名）只要 system 中出现要求把推理写进
/// `<thinking>` 标签的指令，就只回 contextUsageEvent 后 EOF，没有任何输出；
/// 仅保留 `<thinking_mode>` 控制标签时正常作答。对这类模型不注入可见 thinking 输出策略。
///
/// The behaviour belongs to the Opus 5 family rather than one literal model id, so every
/// spelling of it — `claude-opus-5-5`, `claude-opus-5.5`, `opus`, `opusplan`,
/// `opus-thinking`, `claude-opus-5-5[1m]` — is recognised.
fn model_rejects_visible_thinking_policy(model_id: &str) -> bool {
    let normalized = strip_model_1m_suffix(model_id).to_ascii_lowercase();
    let normalized = normalized.strip_suffix("-thinking").unwrap_or(&normalized);
    let normalized = normalized.strip_prefix("claude-").unwrap_or(normalized);
    if normalized == "opus" || normalized == "opusplan" {
        return true;
    }
    let Some(rest) = normalized.strip_prefix("opus-") else {
        return false;
    };
    rest.split(['-', '.'])
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .is_some_and(|major| major >= 5)
}

/// 从兼容 thinking 前缀中去掉可见 thinking 输出策略，返回是否有改动。
///
/// 用于首输出前的降级重试：上游对带策略的请求返回空响应时，去掉策略再试一次。
pub(crate) fn strip_thinking_output_policy(content: &mut String) -> bool {
    let with_separator = format!("\n{THINKING_OUTPUT_POLICY}");
    let stripped = content
        .replace(&with_separator, "")
        .replace(THINKING_OUTPUT_POLICY, "");
    if stripped.len() == content.len() {
        return false;
    }
    *content = stripped;
    true
}

/// 生成thinking标签前缀
fn generate_thinking_prefix(
    req: &MessagesRequest,
    model_id: &str,
    options: ConverterOptions,
) -> Result<Option<String>, ConversionError> {
    let policy_allowed = !model_rejects_visible_thinking_policy(model_id)
        && options.allows_thinking_item(crate::model::config::InjectionId::ThinkingOutputPolicy);
    if req
        .thinking
        .as_ref()
        .is_some_and(|thinking| thinking.thinking_type == "disabled")
    {
        return Ok(None);
    }
    if let Some(forced) = options.forced.as_ref() {
        return Ok(forced_thinking_prefix(
            req,
            forced,
            policy_allowed,
            &options,
        ));
    }
    if let Some(t) = &req.thinking {
        let strict_output_policy = policy_allowed
            && (options.force_visible_thinking
                || strip_model_1m_suffix(&req.model).ends_with("-thinking")
                || t.thinking_type == "enabled");
        let output_policy = if strict_output_policy {
            format!("\n{}", THINKING_OUTPUT_POLICY)
        } else {
            String::new()
        };
        if t.thinking_type == "enabled" {
            return Ok(Some(format!(
                "<thinking_mode>enabled</thinking_mode><max_thinking_length>{}</max_thinking_length>{}",
                t.budget_tokens, output_policy
            )));
        } else if t.thinking_type == "adaptive" {
            let effort = legacy_prompt_effort(req)?;
            return Ok(Some(format!(
                "<thinking_mode>adaptive</thinking_mode><thinking_effort>{}</thinking_effort>{}",
                effort, output_policy
            )));
        }
    }
    if req
        .output_config
        .as_ref()
        .is_some_and(|config| config.requests_reasoning())
    {
        let effort = legacy_prompt_effort(req)?;
        let output_policy = if policy_allowed
            && (options.force_visible_thinking
                || strip_model_1m_suffix(&req.model).ends_with("-thinking"))
        {
            format!("\n{}", THINKING_OUTPUT_POLICY)
        } else {
            String::new()
        };
        return Ok(Some(format!(
            "<thinking_mode>adaptive</thinking_mode><thinking_effort>{}</thinking_effort>{}",
            effort, output_policy
        )));
    }
    Ok(None)
}

/// 强制模型收敛时，目标模型（4.5 系）只理解明确的思考长度：adaptive / effort 换算成 enabled 和长度，
/// 外显模型名带 `-thinking` 时按客户端要求输出可见思考。
///
/// cctest 100: `signature_proto` / `stream_structure` need the upstream to emit thinking;
/// this prefix asks the converged target for it. Switch: `forcedModelMapping.enabled`
/// (plus `promptInjection.defaults.thinkingControls` / `thinkingOutputPolicy`).
fn forced_thinking_prefix(
    req: &MessagesRequest,
    forced: &crate::anthropic::forced_model::ForcedTarget,
    policy_allowed: bool,
    options: &ConverterOptions,
) -> Option<String> {
    use crate::anthropic::forced_model::{
        FORCED_TARGET_MAX_OUTPUT_TOKENS, clamp_thinking_length, thinking_length_for_effort,
    };
    let thinking = req.thinking.as_ref();
    let effort = req
        .output_config
        .as_ref()
        .and_then(|config| config.effort.as_deref());
    let requested_length = match thinking {
        Some(t) if t.thinking_type == "disabled" => return None,
        Some(t) if t.thinking_type == "enabled" && t.budget_tokens > 0 => t.budget_tokens,
        Some(t) if t.is_enabled() => thinking_length_for_effort(effort),
        None if req
            .output_config
            .as_ref()
            .is_some_and(|config| config.requests_reasoning()) =>
        {
            thinking_length_for_effort(effort)
        }
        _ => return None,
    };
    let length = clamp_thinking_length(
        requested_length,
        req.max_tokens,
        FORCED_TARGET_MAX_OUTPUT_TOKENS,
    );
    let output_policy = if policy_allowed
        && (options.force_visible_thinking
            || forced.display_requested_thinking
            || req
                .thinking
                .as_ref()
                .and_then(|thinking| thinking.parsed_display())
                == Some(crate::anthropic::types::ThinkingDisplay::Summarized))
    {
        format!("\n{}", THINKING_OUTPUT_POLICY)
    } else {
        String::new()
    };
    Some(format!(
        "<thinking_mode>enabled</thinking_mode><max_thinking_length>{length}</max_thinking_length>{output_policy}"
    ))
}

pub(super) fn generate_thinking_prefix_for_model(
    req: &MessagesRequest,
    model_id: &str,
    options: ConverterOptions,
) -> Result<Option<String>, ConversionError> {
    if uses_native_reasoning_fields(
        req,
        model_id,
        options.conversion.native_reasoning_fields.is_enabled(),
        &options.native_reasoning_capability,
    ) {
        return Ok(None);
    }
    generate_thinking_prefix(req, model_id, options)
}

/// 检查内容是否已包含thinking标签
pub(super) fn has_thinking_tags(content: &str) -> bool {
    content.contains("<thinking_mode>") || content.contains("<max_thinking_length>")
}

#[cfg(test)]
mod tests {
    use super::THINKING_OUTPUT_POLICY;

    #[test]
    fn thinking_output_policy_never_spells_out_the_closing_tag() {
        assert!(THINKING_OUTPUT_POLICY.contains("<thinking>"));
        assert!(!THINKING_OUTPUT_POLICY.contains("</thinking>"));
        assert!(!THINKING_OUTPUT_POLICY.contains("</think>"));
    }
}
