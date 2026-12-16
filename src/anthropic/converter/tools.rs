//! Tool definition conversion, name mapping, schema cleanup, and tool-choice steering.

use std::collections::HashMap;

use sha2::{Digest, Sha256};

use crate::anthropic::tool_schema_keys::{SchemaKeyMapper, ToolSchemaKeyMap};
use crate::anthropic::tool_use_policy::RequiredToolUse;
use crate::anthropic::types::{MessagesRequest, Tool as AnthropicTool};
use crate::kiro::model::requests::conversation::Message;
use crate::kiro::model::requests::tool::{InputSchema, Tool, ToolSpecification};

use super::schema::{normalize_json_schema, normalize_json_schema_with_report};
use super::{ConversionError, ConverterOptions};
use crate::model::config::InjectionId;
use crate::model::prompt_injection::TextKey;
use crate::model::prompt_injection::catalog::{
    TOOL_CHOICE_ANY_PREFIX, TOOL_CHOICE_ANY_REMINDER, TOOL_CHOICE_NONE_PREFIX,
    TOOL_CHOICE_PARALLEL_DISABLED_PREFIX, TOOL_CHOICE_TOOL_PREFIX, TOOL_CHOICE_TOOL_REMINDER,
};

const EMPTY_TOOL_DESCRIPTION_PLACEHOLDER: &str = "Tool available to the assistant.";

#[cfg(test)]
const PLACEHOLDER_TOOL_DESCRIPTION: &str = "Tool used in conversation history";

const UNAVAILABLE_PLACEHOLDER_TOOL_DESCRIPTION: &str =
    "Tool used earlier in this conversation. It is NOT available in this turn: do not call it.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ToolChoiceDirective {
    Auto,
    Any,
    None,
    Tool(String),
    Unknown,
}

/// 收集历史消息中使用的所有工具名称
pub(super) fn collect_history_tool_names(history: &[Message]) -> Vec<String> {
    let mut tool_names = Vec::new();
    let mut seen_lower = std::collections::HashSet::new();

    for msg in history {
        if let Message::Assistant(assistant_msg) = msg {
            if let Some(ref tool_uses) = assistant_msg.assistant_response_message.tool_uses {
                for tool_use in tool_uses {
                    if seen_lower.insert(tool_use.name.to_ascii_lowercase()) {
                        tool_names.push(tool_use.name.clone());
                    }
                }
            }
        }
    }

    tool_names
}

/// 为历史中使用但不在 tools 列表中的工具创建占位符定义
/// Kiro API 要求：历史消息中引用的工具必须在 currentMessage.tools 中有定义
#[cfg(test)]
pub(super) fn create_placeholder_tool(name: &str, options: ConverterOptions) -> Tool {
    placeholder_tool_with_description(name, PLACEHOLDER_TOOL_DESCRIPTION, options)
}

/// 本轮客户端不允许调用任何工具（tool_choice=none 或未声明 tools）时的历史工具占位定义。
/// 定义本身只用于满足 Kiro 的历史校验；描述明确告知不可调用，响应侧还会丢弃对它的调用。
pub(super) fn create_unavailable_placeholder_tool(name: &str, options: ConverterOptions) -> Tool {
    placeholder_tool_with_description(name, UNAVAILABLE_PLACEHOLDER_TOOL_DESCRIPTION, options)
}

fn placeholder_tool_with_description(
    name: &str,
    description: &str,
    options: ConverterOptions,
) -> Tool {
    let schema = serde_json::json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {}
    });
    let schema = if options.conversion.tool_schema_normalization.is_enabled() {
        normalize_json_schema(schema)
    } else {
        schema
    };
    Tool {
        tool_specification: ToolSpecification {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: InputSchema::from_json(schema),
        },
    }
}

/// Kiro API 工具名称最大长度限制
pub(super) const TOOL_NAME_MAX_LEN: usize = 63;
pub(super) const TOOL_HASH_MARKER: &str = "Hash";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ToolNameMappingSummary {
    pub total: usize,
    pub sanitized: usize,
    pub overlong: usize,
}

fn capitalize_ascii_first(value: &str) -> String {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut result = first.to_ascii_uppercase().to_string();
    result.push_str(chars.as_str());
    result
}

fn sanitize_tool_name(name: &str) -> String {
    let parts: Vec<String> = name
        .split(|c: char| c == '_' || c == '-' || !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();

    let mut iter = parts.into_iter();
    let Some(first) = iter.next() else {
        return "tool".to_string();
    };

    let mut sanitized = first;
    let mut chars = sanitized.chars();
    if let Some(first_char) = chars.next() {
        sanitized = format!("{}{}", first_char.to_ascii_lowercase(), chars.as_str());
    }
    for part in iter {
        sanitized.push_str(&capitalize_ascii_first(&part));
    }

    if sanitized.is_empty() {
        "tool".to_string()
    } else if !sanitized
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic())
    {
        format!("tool{}", capitalize_ascii_first(&sanitized))
    } else {
        sanitized
    }
}

/// Returns the exact deterministic name used when a request tool must be mapped for Kiro.
pub(super) fn deterministic_mapped_tool_name(name: &str) -> String {
    let sanitized = sanitize_tool_name(name);
    if sanitized != name || sanitized.len() > TOOL_NAME_MAX_LEN {
        shorten_tool_name(&sanitized, name)
    } else {
        sanitized
    }
}

/// Whether a Claude Code tool name already satisfies the Kiro tool-name constraint
/// (ASCII letter first, then letters, digits, `_` or `-`, at most 63 characters), so it can be
/// sent verbatim. Kiro's validation mirrors the Claude Code protocol rule
/// `^[a-zA-Z0-9_-]{1,64}$`; the length and leading-letter limits are kept one step stricter.
pub(super) fn is_kiro_safe_tool_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= TOOL_NAME_MAX_LEN
        && chars.next().is_some_and(|ch| ch.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Kiro-side name for a request tool: valid names pass through unchanged when the conversion
/// plan allows it, everything else uses the deterministic camelCase + Hash mapping.
fn kiro_request_tool_name(name: &str, options: &ConverterOptions) -> String {
    if options
        .conversion
        .tool_name_verbatim_when_valid
        .is_enabled()
        && is_kiro_safe_tool_name(name)
    {
        name.to_string()
    } else {
        deterministic_mapped_tool_name(name)
    }
}

/// Exact name emitted by the pre-2026-05-29 mapper for an overlong tool.
/// This is response/history compatibility only; new requests always use the
/// current Kiro-safe mapper above.
pub(super) fn legacy_overlong_mapped_tool_name(name: &str) -> Option<String> {
    if name.len() <= TOOL_NAME_MAX_LEN {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    let hash_hex = format!("{:x}", hasher.finalize());
    let hash_suffix = &hash_hex[..8];
    let prefix_max = TOOL_NAME_MAX_LEN - 1 - 8;
    let prefix = match name.char_indices().nth(prefix_max) {
        Some((index, _)) => &name[..index],
        None => name,
    };
    Some(format!("{prefix}_{hash_suffix}"))
}

/// 生成确定性 Kiro-safe 名称：截断前缀 + Hash + 8 位 SHA256 hex
pub(super) fn shorten_tool_name(name: &str, hash_input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(hash_input.as_bytes());
    let hash_hex = format!("{:x}", hasher.finalize());
    let hash_suffix = &hash_hex[..8];
    // 51 prefix + "Hash" + 8 hash = 63
    let prefix_max = TOOL_NAME_MAX_LEN - TOOL_HASH_MARKER.len() - 8;
    let prefix = match name.char_indices().nth(prefix_max) {
        Some((idx, _)) => &name[..idx],
        None => name,
    };
    format!("{}{}{}", prefix, TOOL_HASH_MARKER, hash_suffix)
}

/// 如果名称超长则缩短，并记录映射（short → original）
pub(super) fn map_tool_name(
    name: &str,
    tool_name_map: &mut HashMap<String, String>,
    options: ConverterOptions,
) -> String {
    if !options.conversion.tool_name_mapping.is_enabled() {
        return name.to_string();
    }
    // Reuse the allocation made for the current tool list (for example a hash fallback after a
    // case-insensitive collision) so history and definitions always agree.
    if let Some(mapped) = tool_name_map
        .iter()
        .find_map(|(mapped, original)| (original == name).then(|| mapped.clone()))
    {
        return mapped;
    }
    let mapped = kiro_request_tool_name(name, &options);
    if mapped != name {
        // `convert_tools` rejects ambiguous allocations before committing this
        // reverse map. Keep this helper non-overwriting as a final invariant for
        // its test-only/direct callers.
        tool_name_map
            .entry(mapped.clone())
            .or_insert_with(|| name.to_string());
    }
    mapped
}

pub(super) fn summarize_tool_name_mapping(
    tool_name_map: &HashMap<String, String>,
) -> ToolNameMappingSummary {
    let mut summary = ToolNameMappingSummary {
        total: tool_name_map.len(),
        ..ToolNameMappingSummary::default()
    };

    for original in tool_name_map.values() {
        let sanitized = sanitize_tool_name(original);
        if sanitized != *original {
            summary.sanitized += 1;
        }
        if original.len() > TOOL_NAME_MAX_LEN || sanitized.len() > TOOL_NAME_MAX_LEN {
            summary.overlong += 1;
        }
    }

    summary
}

fn parse_tool_choice(tool_choice: &Option<serde_json::Value>) -> ToolChoiceDirective {
    let Some(value) = tool_choice else {
        return ToolChoiceDirective::Auto;
    };

    if let Some(choice) = value.as_str() {
        return match choice {
            "auto" => ToolChoiceDirective::Auto,
            "any" => ToolChoiceDirective::Any,
            "none" => ToolChoiceDirective::None,
            _ => ToolChoiceDirective::Unknown,
        };
    }

    let Some(obj) = value.as_object() else {
        return ToolChoiceDirective::Unknown;
    };

    match obj.get("type").and_then(|v| v.as_str()) {
        Some("auto") => ToolChoiceDirective::Auto,
        Some("any") => ToolChoiceDirective::Any,
        Some("none") => ToolChoiceDirective::None,
        Some("tool") => obj
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|name| !name.trim().is_empty())
            .map(|name| ToolChoiceDirective::Tool(name.to_string()))
            .unwrap_or(ToolChoiceDirective::Unknown),
        _ => ToolChoiceDirective::Unknown,
    }
}

fn selected_tool_indices(
    tools: &[AnthropicTool],
    directive: &ToolChoiceDirective,
) -> Result<Vec<usize>, ConversionError> {
    match directive {
        ToolChoiceDirective::None => Ok(Vec::new()),
        ToolChoiceDirective::Tool(requested_name) => {
            let exact = tools
                .iter()
                .enumerate()
                .filter_map(|(idx, tool)| {
                    (tool.name.as_str() == requested_name.as_str()).then_some(idx)
                })
                .collect::<Vec<_>>();
            if !exact.is_empty() {
                return Ok(exact);
            }

            let normalized_requested = sanitize_tool_name(requested_name);
            let normalized = tools
                .iter()
                .enumerate()
                .filter_map(|(idx, tool)| {
                    (sanitize_tool_name(&tool.name) == normalized_requested).then_some(idx)
                })
                .collect::<Vec<_>>();
            match normalized.len() {
                0 => {
                    tracing::warn!(
                        requested_tool = requested_name,
                        "tool_choice requested a tool that is not present in tools; preserving all tools for compatibility"
                    );
                    Ok((0..tools.len()).collect())
                }
                1 => Ok(normalized),
                _ => {
                    tracing::warn!(
                        requested_tool = requested_name,
                        matches = normalized.len(),
                        "tool_choice name matches several tools after normalization; preserving all tools for compatibility"
                    );
                    Ok((0..tools.len()).collect())
                }
            }
        }
        ToolChoiceDirective::Auto | ToolChoiceDirective::Any | ToolChoiceDirective::Unknown => {
            Ok((0..tools.len()).collect())
        }
    }
}

fn allocate_selected_tool_names(
    tools: &[AnthropicTool],
    selected_indices: &[usize],
    existing_tool_name_map: &HashMap<String, String>,
    options: &ConverterOptions,
) -> Result<(Vec<(usize, String)>, HashMap<String, String>), ConversionError> {
    let mut reserved = HashMap::<String, String>::new();
    let mut selected_definition_by_name = HashMap::<String, usize>::new();
    for (mapped, original) in existing_tool_name_map {
        let key = mapped.to_ascii_lowercase();
        if reserved.insert(key, original.clone()).is_some() {
            return Err(ConversionError::UnsupportedContent(
                "existing tool-name reverse map is ambiguous".to_string(),
            ));
        }
    }

    let mut allocated = Vec::with_capacity(selected_indices.len());
    let mut pending_reverse_map = HashMap::new();
    for &idx in selected_indices {
        let tool = &tools[idx];
        let mut mapped = if options.conversion.tool_name_mapping.is_enabled() {
            kiro_request_tool_name(&tool.name, options)
        } else {
            tool.name.clone()
        };
        // Kiro matches tool names case-insensitively. When a verbatim name would collide with a
        // different tool (for example `Read` and `read`), fall back to the hash mapping instead
        // of rejecting the request.
        if mapped == tool.name
            && options.conversion.tool_name_mapping.is_enabled()
            && reserved
                .get(&mapped.to_ascii_lowercase())
                .is_some_and(|previous_original| previous_original != &tool.name)
        {
            mapped = shorten_tool_name(&sanitize_tool_name(&tool.name), &tool.name);
        }
        let collision_key = mapped.to_ascii_lowercase();
        if let Some(previous_original) = reserved.get(&collision_key) {
            if previous_original == &tool.name {
                if let Some(previous_idx) = selected_definition_by_name.get(&collision_key) {
                    if equivalent_tool_definitions(&tools[*previous_idx], tool) {
                        tracing::warn!(
                            original_tool_name = %tool.name,
                            mapped_tool_name = %mapped,
                            "跳过结构完全相同的重复工具定义"
                        );
                        continue;
                    }
                    tracing::warn!(
                        original_tool_name = %tool.name,
                        mapped_tool_name = %mapped,
                        "拒绝同名但定义冲突的工具"
                    );
                    return Err(ConversionError::UnsupportedContent(
                        "duplicate tool definitions with the same name are not structurally equivalent"
                            .to_string(),
                    ));
                }
                // A matching entry supplied by the caller reserves the reverse
                // mapping, but does not itself represent a tool definition.
                // Allow the first selected definition to claim it below.
            } else {
                tracing::warn!(
                    previous_original_tool_name = %previous_original,
                    original_tool_name = %tool.name,
                    mapped_tool_name = %mapped,
                    "拒绝歧义工具名映射"
                );
                return Err(ConversionError::UnsupportedContent(
                    "multiple tool definitions resolve to the same normalized tool name"
                        .to_string(),
                ));
            }
        }
        reserved.insert(collision_key.clone(), tool.name.clone());
        selected_definition_by_name.insert(collision_key, idx);
        if mapped != tool.name {
            pending_reverse_map.insert(mapped.clone(), tool.name.clone());
        }
        allocated.push((idx, mapped));
    }

    Ok((allocated, pending_reverse_map))
}

fn equivalent_tool_definitions(left: &AnthropicTool, right: &AnthropicTool) -> bool {
    left.name == right.name
        && left.description == right.description
        && left.input_schema == right.input_schema
        && left.tool_type == right.tool_type
        && left.max_uses == right.max_uses
        && left.cache_control == right.cache_control
        && left.configs == right.configs
}

fn input_schema_from_json(
    schema: serde_json::Value,
    mapped_tool_name: &str,
    mapper: &SchemaKeyMapper,
    options: ConverterOptions,
) -> Result<(InputSchema, HashMap<String, String>, u32), ConversionError> {
    let (mut schema, schema_limits_adjusted) =
        if options.conversion.tool_schema_normalization.is_enabled() {
            normalize_json_schema_with_report(schema)
        } else {
            (schema, 0)
        };
    let schema_key_mapping = mapper
        .apply_to_schema(mapped_tool_name, &mut schema)
        .map_err(|err| ConversionError::UnsupportedContent(err.to_string()))?;
    Ok((
        InputSchema::from_json(schema),
        schema_key_mapping,
        schema_limits_adjusted,
    ))
}

fn normalize_tool_description(tool_name: &str, description: &str) -> String {
    if !description.trim().is_empty() {
        return description.to_string();
    }

    let tool_name = tool_name.trim();
    if tool_name.is_empty() {
        EMPTY_TOOL_DESCRIPTION_PLACEHOLDER.to_string()
    } else {
        format!("Tool `{}` available to the assistant.", tool_name)
    }
}

/// Kiro treats Anthropic's native code execution declaration as a tool with an empty
/// schema.  That makes the model emit `{}` and leaves the compatibility executor with
/// nothing to run.  Give the upstream model the concrete input contract while keeping
/// the original native declaration on the downstream side.
fn native_code_execution_contract(
    tool: &AnthropicTool,
) -> Option<(serde_json::Value, &'static str)> {
    let kind = tool.tool_type.as_deref()?;
    if !tool.input_schema.is_empty() {
        return None;
    }
    if tool.name == "code_execution" && kind.starts_with("code_execution_") {
        return Some((
            serde_json::json!({
                "type": "object",
                "properties": {
                    "code": {"type": "string", "description": "Python source code to execute"},
                    "language": {"type": "string", "enum": ["python", "python3"]}
                },
                "required": ["code"],
                "additionalProperties": false
            }),
            "Execute Python code and return its stdout and stderr.",
        ));
    }
    if tool.name == "bash_code_execution" && kind.starts_with("bash_code_execution_") {
        return Some((
            serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Shell command to execute"},
                    "language": {"type": "string", "enum": ["bash", "sh"]}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            "Execute a shell command and return its stdout and stderr.",
        ));
    }
    None
}

fn kiro_facing_tool_choice_name(
    req: &MessagesRequest,
    requested_name: &str,
    tool_name_map: &HashMap<String, String>,
) -> String {
    if let Some((mapped, _)) = tool_name_map
        .iter()
        .find(|(_, original)| original.as_str() == requested_name)
    {
        return mapped.clone();
    }

    let Some(tools) = &req.tools else {
        return requested_name.to_string();
    };
    let normalized_requested = sanitize_tool_name(requested_name);
    let mut matches = tools.iter().filter(|tool| {
        tool.name != requested_name && sanitize_tool_name(&tool.name) == normalized_requested
    });
    let Some(tool) = matches.next() else {
        return requested_name.to_string();
    };
    if matches.next().is_some() {
        return requested_name.to_string();
    }
    tool_name_map
        .iter()
        .find(|(_, original)| original.as_str() == tool.name)
        .map(|(mapped, _)| mapped.clone())
        .unwrap_or_else(|| tool.name.clone())
}

pub(super) fn generate_tool_choice_prefix(
    req: &MessagesRequest,
    tool_name_map: &HashMap<String, String>,
    options: ConverterOptions,
) -> Option<String> {
    if !options.inject_tool_choice_item(InjectionId::ToolChoicePrefix) {
        return None;
    }

    let directive = parse_tool_choice(&req.tool_choice);
    let parallel_disabled = directive != ToolChoiceDirective::None
        && request_declares_tools(req)
        && parallel_tool_use_disabled(&req.tool_choice);
    let prefix = tool_choice_directive_prefix(req, directive, tool_name_map);
    if !parallel_disabled {
        return prefix;
    }
    Some(match prefix {
        Some(prefix) => format!("{prefix} {TOOL_CHOICE_PARALLEL_DISABLED_PREFIX}"),
        None => TOOL_CHOICE_PARALLEL_DISABLED_PREFIX.to_string(),
    })
}

/// any/tool 的当前轮提醒，追加在当前 user 消息末尾。系统级前缀离生成位置太远，
/// 实测 any/tool 仍几乎总是只回文本；把约束放在最近的位置能提高遵从率，但仍不是硬保证。
pub(super) fn generate_tool_choice_turn_reminder(
    req: &MessagesRequest,
    tool_name_map: &HashMap<String, String>,
    options: ConverterOptions,
) -> Option<String> {
    if !options.inject_tool_choice_item(InjectionId::ToolChoiceTurnReminder)
        || !request_declares_tools(req)
    {
        return None;
    }
    match parse_tool_choice(&req.tool_choice) {
        ToolChoiceDirective::Any => Some(TOOL_CHOICE_ANY_REMINDER.to_string()),
        ToolChoiceDirective::Tool(name) => Some(TOOL_CHOICE_TOOL_REMINDER.replace(
            "{name}",
            &kiro_facing_tool_choice_name(req, &name, tool_name_map),
        )),
        _ => None,
    }
}

/// 请求要求本轮必须产生的工具调用（用于响应侧违规诊断）。
pub(super) fn required_response_tool_use(
    req: &MessagesRequest,
    options: &ConverterOptions,
) -> Option<RequiredToolUse> {
    if !options.tool_choice_steering_enabled() || !request_declares_tools(req) {
        return None;
    }
    match parse_tool_choice(&req.tool_choice) {
        ToolChoiceDirective::Any => Some(RequiredToolUse::Any),
        ToolChoiceDirective::Tool(name) => Some(RequiredToolUse::Named(name)),
        _ => None,
    }
}

fn tool_choice_directive_prefix(
    req: &MessagesRequest,
    directive: ToolChoiceDirective,
    tool_name_map: &HashMap<String, String>,
) -> Option<String> {
    match directive {
        ToolChoiceDirective::Any => Some(TOOL_CHOICE_ANY_PREFIX.to_string()),
        ToolChoiceDirective::Tool(name) => {
            let kiro_name = kiro_facing_tool_choice_name(req, &name, tool_name_map);
            Some(TOOL_CHOICE_TOOL_PREFIX.replace("{name}", &kiro_name))
        }
        ToolChoiceDirective::None
            if request_declares_tools(req) || request_history_has_tool_use(req) =>
        {
            Some(TOOL_CHOICE_NONE_PREFIX.to_string())
        }
        // 未声明 tools 时客户端同样不允许调用工具；只有历史里出现过工具调用（会生成占位定义）时才需要提示。
        ToolChoiceDirective::Auto | ToolChoiceDirective::Unknown
            if !request_declares_tools(req) && request_history_has_tool_use(req) =>
        {
            Some(TOOL_CHOICE_NONE_PREFIX.to_string())
        }
        _ => None,
    }
}

/// Anthropic `tool_choice.disable_parallel_tool_use`（auto/any/tool 均可携带）。
fn parallel_tool_use_disabled(tool_choice: &Option<serde_json::Value>) -> bool {
    tool_choice
        .as_ref()
        .and_then(|value| value.get("disable_parallel_tool_use"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Kiro 没有并行工具调用开关：请求要求禁用并行时，响应侧最多保留一个 tool_use。
pub(super) fn max_response_tool_uses(
    req: &MessagesRequest,
    options: &ConverterOptions,
) -> Option<usize> {
    (options.tool_choice_steering_enabled()
        && parse_tool_choice(&req.tool_choice) != ToolChoiceDirective::None
        && parallel_tool_use_disabled(&req.tool_choice))
    .then_some(1)
}

fn request_declares_tools(req: &MessagesRequest) -> bool {
    req.tools.as_ref().is_some_and(|tools| !tools.is_empty())
}

/// 请求是否声明了 Claude Code 的 Write 或 Edit 工具（分块写入策略的作用对象）。
pub(super) fn request_declares_write_or_edit(req: &MessagesRequest) -> bool {
    req.tools
        .iter()
        .flatten()
        .any(|tool| matches!(tool.name.as_str(), "Write" | "Edit"))
}

fn request_history_has_tool_use(req: &MessagesRequest) -> bool {
    req.messages.iter().any(|message| {
        message.content.as_array().is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(|value| value.as_str()) == Some("tool_use"))
        })
    })
}

/// 本轮客户端是否不允许调用任何工具：未声明 tools，或 tool_choice=none（结构化 tool_choice 处理开启时）。
pub(super) fn tools_unavailable_this_turn(
    req: &MessagesRequest,
    options: &ConverterOptions,
) -> bool {
    !request_declares_tools(req)
        || (options.tool_choice_steering_enabled()
            && parse_tool_choice(&req.tool_choice) == ToolChoiceDirective::None)
}

/// 转换工具定义
#[derive(Debug, Default)]
pub(super) struct ConvertedTools {
    pub(super) tools: Vec<Tool>,
    pub(super) tool_cache_point_insert_after: Vec<usize>,
    pub(super) tool_schema_key_map: ToolSchemaKeyMap,
    /// Write/Edit 描述后缀至少加到了一个工具上。
    pub(super) chunked_suffix_applied: bool,
    pub(super) schema_limits_adjusted: u32,
    /// 由 toolset 条目（如 `computer_toolset_20260801`）展开出的成员工具：客户端侧工具名 → toolset 名。
    pub(super) toolset_members: HashMap<String, String>,
}

/// Replaces every toolset entry with its enabled member tools, sent upstream as ordinary tools.
/// A member whose name is already used by another client tool is skipped, so the client tool keeps
/// its name and the request stays valid. Returns `None` when the request declares no toolset.
fn expand_toolsets(
    tools: &[AnthropicTool],
) -> Option<(Vec<AnthropicTool>, HashMap<String, String>)> {
    let is_toolset = |tool: &AnthropicTool| {
        crate::anthropic::anthropic_tools::toolset_members(tool.tool_type.as_deref(), None)
            .is_some()
    };
    if !tools.iter().any(is_toolset) {
        return None;
    }
    let mut taken: std::collections::HashSet<String> = tools
        .iter()
        .filter(|tool| !is_toolset(tool))
        .map(|tool| tool.name.to_ascii_lowercase())
        .collect();
    let mut expanded = Vec::with_capacity(tools.len() + 16);
    let mut members_by_name = HashMap::new();
    for tool in tools {
        let Some((toolset_name, members)) = crate::anthropic::anthropic_tools::toolset_members(
            tool.tool_type.as_deref(),
            tool.configs.as_ref(),
        ) else {
            expanded.push(tool.clone());
            continue;
        };
        let first_member = expanded.len();
        for member in members {
            // Kiro matches tool names case-insensitively.
            if !taken.insert(member.name.to_ascii_lowercase()) {
                tracing::warn!(
                    toolset = toolset_name,
                    member = member.name,
                    "toolset member name collides with another declared tool; member skipped"
                );
                continue;
            }
            let serde_json::Value::Object(schema) = member.input_schema else {
                continue;
            };
            expanded.push(AnthropicTool {
                tool_type: None,
                name: member.name.to_string(),
                description: member.description.to_string(),
                input_schema: schema.into_iter().collect(),
                max_uses: None,
                allowed_domains: None,
                blocked_domains: None,
                cache_control: None,
                configs: None,
            });
            members_by_name.insert(member.name.to_string(), toolset_name.to_string());
        }
        // The toolset entry's cache breakpoint marks the end of the toolset definition.
        if let Some(cache_control) = &tool.cache_control
            && expanded.len() > first_member
            && let Some(last) = expanded.last_mut()
        {
            last.cache_control = Some(cache_control.clone());
        }
    }
    Some((expanded, members_by_name))
}

pub(super) fn convert_tools(
    tools: &Option<Vec<AnthropicTool>>,
    tool_choice: &Option<serde_json::Value>,
    tool_name_map: &mut HashMap<String, String>,
    options: ConverterOptions,
) -> Result<ConvertedTools, ConversionError> {
    let Some(tools) = tools else {
        return Ok(ConvertedTools::default());
    };
    let expanded = expand_toolsets(tools);
    let (tools, toolset_members) = match &expanded {
        Some((expanded, members)) => (expanded.as_slice(), members.clone()),
        None => (tools.as_slice(), HashMap::new()),
    };
    let directive = if options.tool_choice_steering_enabled() {
        parse_tool_choice(tool_choice)
    } else {
        ToolChoiceDirective::Auto
    };
    let selected_indices = selected_tool_indices(tools, &directive)?;
    let (allocated_tools, pending_reverse_map) =
        allocate_selected_tool_names(tools, &selected_indices, tool_name_map, &options)?;

    let mut converted = Vec::new();
    let mut chunked_suffix_applied = false;
    let mut cache_point_insert_after = Vec::new();
    let mut tool_schema_key_map = ToolSchemaKeyMap::default();
    let mut schema_limits_adjusted = 0u32;
    let schema_key_mapper = match SchemaKeyMapper::new(
        options.conversion.tool_schema_key_mapping,
        options.conversion.tool_schema_key_validation_regex.clone(),
    ) {
        Ok(mapper) => mapper,
        Err(err) => return Err(ConversionError::UnsupportedContent(err.to_string())),
    };

    if options.kiro_cache_point_enabled && !options.kiro_cache_point_tools_only {
        tracing::debug!(
            "kiroCachePointToolsOnly is disabled, but this phase only supports tool-level cachePoint insertion"
        );
    }

    for (idx, mapped_name) in allocated_tools {
        let t = &tools[idx];
        let native_execution = native_code_execution_contract(t).or_else(|| {
            crate::anthropic::anthropic_tools::anthropic_tool_contract(
                t.tool_type.as_deref(),
                &t.name,
                !t.input_schema.is_empty(),
            )
        });
        let description = native_execution
            .as_ref()
            .map(|(_, description)| (*description).to_string())
            .unwrap_or_else(|| normalize_tool_description(&t.name, &t.description));

        // 对 Write/Edit 工具追加自定义描述后缀
        let suffix = if options.allows(InjectionId::ChunkedWriteToolSuffix) {
            match t.name.as_str() {
                "Write" => options
                    .injections
                    .text(TextKey::ChunkedWriteToolSuffixWrite)
                    .trim(),
                "Edit" => options
                    .injections
                    .text(TextKey::ChunkedWriteToolSuffixEdit)
                    .trim(),
                _ => "",
            }
        } else {
            ""
        };
        if !suffix.is_empty() {
            chunked_suffix_applied = true;
        }
        // 限制客户端描述长度为 10000 字符（安全截断 UTF-8，单次遍历）。先截断客户端描述再追加
        // 代理自己的策略后缀，避免长描述把后缀截掉。
        let mut description = match description.char_indices().nth(10000) {
            Some((idx, _)) => description[..idx].to_string(),
            None => description,
        };
        if !suffix.is_empty() {
            description.push('\n');
            description.push_str(suffix);
        }

        let converted_idx = converted.len();
        let has_cache_control = t.cache_control.is_some();
        let schema = native_execution
            .as_ref()
            .map(|(schema, _)| schema.clone())
            .unwrap_or_else(|| serde_json::json!(t.input_schema));
        let (input_schema, schema_key_mapping, adjusted_limits) =
            input_schema_from_json(schema, &mapped_name, &schema_key_mapper, options.clone())?;
        schema_limits_adjusted = schema_limits_adjusted.saturating_add(adjusted_limits);
        if !schema_key_mapping.is_empty() {
            tool_schema_key_map.insert_tool_mapping(mapped_name.clone(), schema_key_mapping);
        }

        converted.push(Tool {
            tool_specification: ToolSpecification {
                name: mapped_name,
                description,
                input_schema,
            },
        });
        if options.kiro_cache_point_enabled && has_cache_control {
            cache_point_insert_after.push(converted_idx);
        }
    }

    // Commit only after every selected definition and schema converted
    // successfully, so callers never observe a partial or collision-overwritten
    // reverse map.
    tool_name_map.extend(pending_reverse_map);

    Ok(ConvertedTools {
        tools: converted,
        tool_cache_point_insert_after: cache_point_insert_after,
        tool_schema_key_map,
        chunked_suffix_applied,
        schema_limits_adjusted,
        toolset_members,
    })
}

#[cfg(test)]
mod computer_toolset_tests {
    use super::*;
    use crate::anthropic::converter::convert_request;

    fn request(tools: serde_json::Value, messages: serde_json::Value) -> MessagesRequest {
        serde_json::from_value(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 1024,
            "tools": tools,
            "messages": messages
        }))
        .expect("valid request")
    }

    fn user_turn() -> serde_json::Value {
        serde_json::json!([{"role": "user", "content": "open the settings page"}])
    }

    fn upstream_tools(req: &MessagesRequest) -> Vec<Tool> {
        convert_request(req)
            .expect("conversion succeeds")
            .conversation_state
            .current_message
            .user_input_message
            .user_input_message_context
            .tools
    }

    fn names(tools: &[Tool]) -> Vec<String> {
        tools
            .iter()
            .map(|tool| tool.tool_specification.name.clone())
            .collect()
    }

    #[test]
    fn computer_toolset_entry_expands_to_ordinary_member_tools() {
        let req = request(
            serde_json::json!([
                {"type": "computer_toolset_20260801"},
                {"name": "Read", "description": "read a file", "input_schema": {"type": "object", "properties": {}}}
            ]),
            user_turn(),
        );
        let tools = upstream_tools(&req);
        let names = names(&tools);
        assert_eq!(names.len(), 18, "{names:?}");
        assert_eq!(names[0], "screenshot");
        assert_eq!(names[16], "wait");
        assert_eq!(names[17], "Read");
        let left_click = tools
            .iter()
            .find(|tool| tool.tool_specification.name == "left_click")
            .unwrap();
        let schema = serde_json::to_value(&left_click.tool_specification.input_schema).unwrap();
        let schema = schema.get("json").unwrap_or(&schema);
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["coordinate"]["type"], "array");
        assert!(!left_click.tool_specification.description.is_empty());

        let result = convert_request(&req).unwrap();
        let policy = &result.response_tool_policy;
        assert_eq!(policy.toolset_name("left_click"), Some("computer"));
        assert_eq!(policy.toolset_name("screenshot"), Some("computer"));
        assert_eq!(policy.toolset_name("Read"), None);
        assert!(result.known_tool_names.contains("left_click"));
    }

    #[test]
    fn disabled_members_are_not_expanded() {
        let req = request(
            serde_json::json!([
                {"type": "computer_toolset_20260801", "configs": {"zoom": {"enabled": false}, "wait": {"enabled": false}}}
            ]),
            user_turn(),
        );
        let names = names(&upstream_tools(&req));
        assert_eq!(names.len(), 15);
        assert!(!names.iter().any(|name| name == "zoom" || name == "wait"));
        let result = convert_request(&req).unwrap();
        assert_eq!(result.response_tool_policy.toolset_name("zoom"), None);
    }

    #[test]
    fn member_colliding_with_a_client_tool_is_skipped() {
        let req = request(
            serde_json::json!([
                {"name": "Type", "description": "client type tool", "input_schema": {"type": "object", "properties": {"value": {"type": "string"}}}},
                {"type": "computer_toolset_20260801"},
                {"name": "screenshot", "description": "client screenshot", "input_schema": {"type": "object", "properties": {}}}
            ]),
            user_turn(),
        );
        let tools = upstream_tools(&req);
        let names = names(&tools);
        // 17 members minus the two whose names the client already uses, plus the two client tools.
        assert_eq!(names.len(), 17, "{names:?}");
        assert_eq!(
            names
                .iter()
                .filter(|name| name.eq_ignore_ascii_case("screenshot"))
                .count(),
            1
        );
        let screenshot = tools
            .iter()
            .find(|tool| tool.tool_specification.name == "screenshot")
            .unwrap();
        assert_eq!(
            screenshot.tool_specification.description,
            "client screenshot"
        );
        assert!(!names.iter().any(|name| name == "type"));
        let result = convert_request(&req).unwrap();
        let policy = &result.response_tool_policy;
        assert_eq!(policy.toolset_name("screenshot"), None);
        assert_eq!(policy.toolset_name("type"), None);
        assert_eq!(policy.toolset_name("left_click"), Some("computer"));
    }

    #[test]
    fn toolset_cache_breakpoint_moves_to_the_last_member() {
        let tools = Some(vec![
            serde_json::from_value::<AnthropicTool>(serde_json::json!({
                "type": "computer_toolset_20260801",
                "cache_control": {"type": "ephemeral"}
            }))
            .unwrap(),
        ]);
        let (expanded, members) = expand_toolsets(tools.as_deref().unwrap()).unwrap();
        assert_eq!(expanded.len(), 17);
        assert_eq!(members.len(), 17);
        assert!(
            expanded[..16]
                .iter()
                .all(|tool| tool.cache_control.is_none())
        );
        assert_eq!(
            expanded[16].cache_control,
            Some(serde_json::json!({"type": "ephemeral"}))
        );
        assert!(expanded.iter().all(|tool| tool.tool_type.is_none()));
    }

    #[test]
    fn toolset_name_on_replayed_history_blocks_is_ignored() {
        let req = request(
            serde_json::json!([{"type": "computer_toolset_20260801"}]),
            serde_json::json!([
                {"role": "user", "content": "click the button"},
                {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "toolu_01a", "name": "left_click", "toolset_name": "computer", "input": {"coordinate": [512, 742]}},
                        {"type": "tool_use", "id": "toolu_01b", "name": "screenshot", "toolset_name": "computer", "input": {}}
                    ]},
                {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "toolu_01a", "toolset_name": "computer", "content": [{"type": "text", "text": "OK"}]},
                        {"type": "tool_result", "tool_use_id": "toolu_01b", "toolset_name": "computer", "content": [{"type": "text", "text": "OK"}]}
                    ]}
            ]),
        );
        let result = convert_request(&req).expect("toolset_name fields do not break conversion");
        let assistant = result
            .conversation_state
            .history
            .iter()
            .find_map(|message| match message {
                Message::Assistant(assistant) => Some(assistant),
                _ => None,
            })
            .expect("assistant history turn");
        let tool_uses = assistant
            .assistant_response_message
            .tool_uses
            .as_ref()
            .expect("history tool uses");
        assert_eq!(tool_uses.len(), 2);
        assert_eq!(tool_uses[0].name, "left_click");
        assert_eq!(
            tool_uses[0].input["coordinate"],
            serde_json::json!([512, 742])
        );
        let results = &result
            .conversation_state
            .current_message
            .user_input_message
            .user_input_message_context
            .tool_results;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].tool_use_id, "toolu_01a");
        let serialized = serde_json::to_string(&result.conversation_state).unwrap();
        assert!(!serialized.contains("toolset_name"));
    }

    #[test]
    fn tool_choice_none_blocks_toolset_members() {
        let mut req = request(
            serde_json::json!([{"type": "computer_toolset_20260801"}]),
            user_turn(),
        );
        req.tool_choice = Some(serde_json::json!({"type": "none"}));
        let result = convert_request(&req).unwrap();
        assert!(result.response_tool_policy.is_unavailable("left_click"));
    }
}
