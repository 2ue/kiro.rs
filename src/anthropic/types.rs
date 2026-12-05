//! Anthropic API 类型定义

use serde::{Deserialize, Serialize, ser::SerializeStruct};
use std::collections::HashMap;

// === 错误响应 ===

/// API 错误响应
#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    #[serde(rename = "type")]
    pub response_type: &'static str,
    pub error: ErrorDetail,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// 错误详情
#[derive(Debug, Serialize)]
pub struct ErrorDetail {
    #[serde(rename = "type")]
    pub error_type: String,
    pub message: String,
}

impl ErrorResponse {
    /// 创建新的错误响应
    pub fn new(error_type: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            response_type: "error",
            error: ErrorDetail {
                error_type: error_type.into(),
                message: message.into(),
            },
            request_id: None,
        }
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    /// 创建认证错误响应
    #[allow(dead_code)]
    pub fn authentication_error() -> Self {
        Self::new("authentication_error", "Invalid API key")
    }
}

// === Models 端点类型 ===

/// 模型信息
///
/// 序列化结果是 Claude Code 协议 `/v1/models` 形态（`type: "model"`、`display_name`、
/// RFC3339 `created_at`）的超集，保留旧的 `object`/`created`/`owned_by` 字段兼容已有客户端。
#[derive(Debug, Serialize, Clone)]
pub struct Model {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub created_at: String,
    pub owned_by: String,
    pub display_name: String,
    #[serde(rename = "type")]
    pub model_type: String,
    pub max_tokens: i32,
    #[serde(rename = "maxInputTokens", skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<i32>,
    #[serde(rename = "contextWindow", skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i32>,
    /// Official snake_case `max_input_tokens` and `capabilities`, set for the display models a
    /// forced mapping lists (the camelCase fields above stay for existing clients).
    #[serde(rename = "max_input_tokens", skip_serializing_if = "Option::is_none")]
    pub official_max_input_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<serde_json::Value>,
}

/// 模型列表响应（Claude Code 协议分页字段 + 旧 `object` 字段）
#[derive(Debug, Serialize)]
pub struct ModelsResponse {
    pub object: String,
    pub data: Vec<Model>,
    pub has_more: bool,
    pub first_id: Option<String>,
    pub last_id: Option<String>,
}

/// `/v1/models` 分页参数（Claude Code 协议：`limit`、`after_id`、`before_id`）
#[derive(Debug, Default, Deserialize)]
pub struct ModelsQuery {
    pub limit: Option<usize>,
    pub after_id: Option<String>,
    pub before_id: Option<String>,
}

const MODELS_PAGE_MAX_LIMIT: usize = 1000;

impl ModelsResponse {
    pub fn from_models(data: Vec<Model>) -> Self {
        Self {
            object: "list".to_string(),
            first_id: data.first().map(|model| model.id.clone()),
            last_id: data.last().map(|model| model.id.clone()),
            has_more: false,
            data,
        }
    }

    /// Pages `data` by cursor. Without `limit` the whole list is returned, so clients that
    /// never paginate still see every model.
    pub fn paginate(data: Vec<Model>, query: &ModelsQuery) -> Self {
        let mut start = 0;
        let mut end = data.len();
        if let Some(after_id) = query.after_id.as_deref() {
            start = data
                .iter()
                .position(|model| model.id == after_id)
                .map_or(data.len(), |index| index + 1);
        }
        if let Some(before_id) = query.before_id.as_deref() {
            end = data
                .iter()
                .position(|model| model.id == before_id)
                .unwrap_or(0);
        }
        let window: Vec<Model> = data.into_iter().take(end).skip(start.min(end)).collect();
        let Some(limit) = query
            .limit
            .map(|limit| limit.clamp(1, MODELS_PAGE_MAX_LIMIT))
        else {
            return Self::from_models(window);
        };
        let has_more = window.len() > limit;
        let page = if query.before_id.is_some() && query.after_id.is_none() {
            // Backward paging keeps the items closest to the cursor.
            let skip = window.len().saturating_sub(limit);
            window.into_iter().skip(skip).collect()
        } else {
            window.into_iter().take(limit).collect()
        };
        Self {
            has_more,
            ..Self::from_models(page)
        }
    }
}

/// RFC3339 form of a Unix timestamp for the `created_at` model field.
pub fn model_created_at_rfc3339(created: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(created, 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// === Messages 端点类型 ===

pub const THINKING_EFFORT_VALUES: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Thinking 配置
#[derive(Debug, Deserialize, Clone)]
pub struct Thinking {
    #[serde(rename = "type")]
    pub thinking_type: String,
    #[serde(
        default = "default_budget_tokens",
        deserialize_with = "deserialize_budget_tokens"
    )]
    pub budget_tokens: i32,
    /// `thinking.display`（`summarized` / `omitted` / `updates`）。保留原始 JSON 值，
    /// 非法值不报错，按默认处理（见 [`Thinking::display_mode`]）。
    #[serde(default, deserialize_with = "deserialize_present_display")]
    pub display: Option<serde_json::Value>,
}

/// `thinking.display` 的解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingDisplay {
    /// 默认：正常下发 thinking 文本。
    #[default]
    Summarized,
    /// thinking 块只下发空文本和 signature。
    Omitted,
    /// Beta `thinking-display-updates-2026-08-18`（Claude Code 交互请求会发送）：推理块与
    /// `omitted` 一样只有空文本和 signature，只有工具调用之间的进度说明带文字。Kiro 不区分
    /// 进度说明和推理，所以本地上游按 `omitted` 下发；外部池原样转发该值。
    Updates,
}

impl ThinkingDisplay {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Summarized => "summarized",
            Self::Omitted => "omitted",
            Self::Updates => "updates",
        }
    }

    /// Whether reasoning text is withheld from the client (signatures are still sent).
    pub fn hides_reasoning(self) -> bool {
        matches!(self, Self::Omitted | Self::Updates)
    }

    /// The official default `display` for a model when the request leaves it out. Claude Opus 5,
    /// Opus 5.5, Sonnet 5, Sonnet 5.5 and the Fable/Mythos 5 family default to `omitted`
    /// (thinking runs, its text stays hidden until the request opts in); earlier models default
    /// to `summarized`. `model` may be the client name (`claude-sonnet-5-5`) or the Kiro one
    /// (`claude-sonnet-5.5`).
    pub fn default_for_model(model: &str) -> Self {
        let name = model.trim().to_ascii_lowercase().replace('.', "-");
        let name = name.strip_prefix("claude-").unwrap_or(&name);
        let hidden_by_default = [
            "opus-5-5",
            "opus-5",
            "sonnet-5-5",
            "sonnet-5",
            "fable-5-1",
            "fable-5",
            "mythos-5-1",
            "mythos-5",
            "mythos-preview",
        ]
        .iter()
        // A dated or variant suffix (`-20260801`, `-thinking`) belongs to the same family.
        .any(|family| name == *family || name.starts_with(&format!("{family}-")));
        if hidden_by_default {
            Self::Omitted
        } else {
            Self::Summarized
        }
    }
}

impl Thinking {
    /// 是否启用了 thinking（enabled 或 adaptive）
    pub fn is_enabled(&self) -> bool {
        self.thinking_type == "enabled" || self.thinking_type == "adaptive"
    }

    /// 解析 `thinking.display`；缺省、`null` 与非法值都返回 `None`。
    pub fn parsed_display(&self) -> Option<ThinkingDisplay> {
        match self.display.as_ref()?.as_str()? {
            "summarized" => Some(ThinkingDisplay::Summarized),
            "omitted" => Some(ThinkingDisplay::Omitted),
            "updates" => Some(ThinkingDisplay::Updates),
            _ => None,
        }
    }

    /// 宽容解析 `thinking.display`：缺省时用 `model_default`（模型的官方默认值），非法值
    /// 记录日志后同样按 `model_default` 处理。
    pub fn display_mode(&self, model_default: ThinkingDisplay) -> ThinkingDisplay {
        match (self.display.as_ref(), self.parsed_display()) {
            (_, Some(display)) => display,
            (None | Some(serde_json::Value::Null), None) => model_default,
            (Some(value), None) => {
                tracing::warn!(
                    thinking_display = %value,
                    "ignoring unsupported thinking.display value; using the model default"
                );
                model_default
            }
        }
    }
}

impl Serialize for Thinking {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Entry policy already resolved fallback or preservation; do not discard explicit null.
        let display = self.display.as_ref();
        let field_count = if self.thinking_type == "enabled" {
            2
        } else {
            1
        } + usize::from(display.is_some());
        let mut state = serializer.serialize_struct("Thinking", field_count)?;
        state.serialize_field("type", &self.thinking_type)?;
        if self.thinking_type == "enabled" {
            state.serialize_field("budget_tokens", &self.budget_tokens)?;
        }
        if let Some(display) = display {
            state.serialize_field("display", display)?;
        }
        state.end()
    }
}

fn deserialize_present_display<'de, D>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

fn default_budget_tokens() -> i32 {
    0
}
fn deserialize_budget_tokens<'de, D>(deserializer: D) -> Result<i32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    i32::deserialize(deserializer)
}

/// 宽容解析 stop_sequences：单个字符串视为一项，数组中只取非空字符串，
/// 其余形态忽略并记日志，不因格式问题拒绝整个请求。
fn deserialize_stop_sequences<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(normalize_stop_sequences(value))
}

fn normalize_stop_sequences(value: Option<serde_json::Value>) -> Option<Vec<String>> {
    let sequences = match value? {
        serde_json::Value::Null => return None,
        serde_json::Value::String(sequence) => vec![sequence],
        serde_json::Value::Array(items) => {
            let total = items.len();
            let sequences: Vec<String> = items
                .into_iter()
                .filter_map(|item| match item {
                    serde_json::Value::String(sequence) => Some(sequence),
                    _ => None,
                })
                .collect();
            if sequences.len() != total {
                tracing::warn!(
                    ignored = total - sequences.len(),
                    "ignoring non-string stop_sequences entries"
                );
            }
            sequences
        }
        other => {
            tracing::warn!(
                kind = json_value_kind(&other),
                "ignoring stop_sequences that is neither a string nor an array"
            );
            return None;
        }
    };
    let sequences: Vec<String> = sequences.into_iter().filter(|s| !s.is_empty()).collect();
    (!sequences.is_empty()).then_some(sequences)
}

fn json_value_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

fn deserialize_nullable_map<'de, D>(
    deserializer: D,
) -> Result<HashMap<String, serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(
        Option::<HashMap<String, serde_json::Value>>::deserialize(deserializer)?
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(ids: &[&str]) -> Vec<Model> {
        ids.iter()
            .map(|id| Model {
                id: id.to_string(),
                object: "model".to_string(),
                created: 0,
                created_at: model_created_at_rfc3339(0),
                owned_by: "anthropic".to_string(),
                display_name: id.to_string(),
                model_type: "model".to_string(),
                max_tokens: 1,
                max_input_tokens: None,
                context_window: None,
                official_max_input_tokens: None,
                capabilities: None,
            })
            .collect()
    }

    fn page_ids(response: &ModelsResponse) -> Vec<&str> {
        response
            .data
            .iter()
            .map(|model| model.id.as_str())
            .collect()
    }

    #[test]
    fn models_pagination_follows_cursors() {
        let all = || listed(&["a", "b", "c", "d"]);
        let query = |limit, after: Option<&str>, before: Option<&str>| ModelsQuery {
            limit,
            after_id: after.map(str::to_string),
            before_id: before.map(str::to_string),
        };

        let full = ModelsResponse::paginate(all(), &ModelsQuery::default());
        assert_eq!(page_ids(&full), ["a", "b", "c", "d"]);
        assert!(!full.has_more);

        let first = ModelsResponse::paginate(all(), &query(Some(2), None, None));
        assert_eq!(page_ids(&first), ["a", "b"]);
        assert!(first.has_more);
        assert_eq!(first.last_id.as_deref(), Some("b"));

        let next = ModelsResponse::paginate(all(), &query(Some(2), Some("b"), None));
        assert_eq!(page_ids(&next), ["c", "d"]);
        assert!(!next.has_more);

        let back = ModelsResponse::paginate(all(), &query(Some(1), None, Some("c")));
        assert_eq!(page_ids(&back), ["b"]);
        assert!(back.has_more);

        let unknown = ModelsResponse::paginate(all(), &query(Some(2), Some("zzz"), None));
        assert!(unknown.data.is_empty());
        assert!(!unknown.has_more);
    }

    #[test]
    fn stop_sequences_are_parsed_leniently() {
        let parse = |stop_sequences: serde_json::Value| -> Option<Vec<String>> {
            serde_json::from_value::<MessagesRequest>(serde_json::json!({
                "model": "claude-sonnet-4-5",
                "max_tokens": 16,
                "messages": [{"role": "user", "content": "hi"}],
                "stop_sequences": stop_sequences,
            }))
            .expect("request with any stop_sequences shape still parses")
            .stop_sequences
        };

        assert_eq!(
            parse(serde_json::json!(["END", "STOP"])),
            Some(vec!["END".to_string(), "STOP".to_string()])
        );
        assert_eq!(
            parse(serde_json::json!("END")),
            Some(vec!["END".to_string()])
        );
        assert_eq!(
            parse(serde_json::json!(["END", 3, null, "", {"a": 1}])),
            Some(vec!["END".to_string()])
        );
        assert_eq!(parse(serde_json::json!([1, 2])), None);
        assert_eq!(parse(serde_json::json!(42)), None);
        assert_eq!(parse(serde_json::json!({"a": "END"})), None);
        assert_eq!(parse(serde_json::Value::Null), None);
    }

    #[test]
    fn default_display_follows_the_official_per_model_defaults() {
        for model in [
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-sonnet-5-5",
            "claude-sonnet-5",
            "claude-sonnet-5.5",
            "claude-opus-5.5",
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-mythos-5-1",
            "claude-mythos-preview",
            "claude-opus-5-5-20260801",
            "CLAUDE-SONNET-5-5",
        ] {
            assert_eq!(
                ThinkingDisplay::default_for_model(model),
                ThinkingDisplay::Omitted,
                "{model}"
            );
        }
        for model in [
            "claude-opus-4-8",
            "claude-sonnet-4-6",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-haiku-5-5",
            "sonnet-thinking",
            "claude-sonnet-50",
            "",
        ] {
            assert_eq!(
                ThinkingDisplay::default_for_model(model),
                ThinkingDisplay::Summarized,
                "{model}"
            );
        }
    }

    #[test]
    fn thinking_display_is_parsed_leniently() {
        let parse = |value: serde_json::Value| -> Thinking {
            serde_json::from_value(value).expect("thinking")
        };

        let omitted = parse(serde_json::json!({"type": "adaptive", "display": "omitted"}));
        assert_eq!(
            omitted.display_mode(ThinkingDisplay::Summarized),
            ThinkingDisplay::Omitted
        );
        let summarized = parse(serde_json::json!({"type": "adaptive", "display": "summarized"}));
        assert_eq!(
            summarized.display_mode(ThinkingDisplay::Summarized),
            ThinkingDisplay::Summarized
        );
        let missing = parse(serde_json::json!({"type": "adaptive"}));
        assert_eq!(
            missing.display_mode(ThinkingDisplay::Summarized),
            ThinkingDisplay::Summarized
        );
        // 非法字符串与非法类型都不报错，按默认处理。
        let bogus = parse(serde_json::json!({"type": "adaptive", "display": "bogus"}));
        assert_eq!(
            bogus.display_mode(ThinkingDisplay::Summarized),
            ThinkingDisplay::Summarized
        );
        let wrong_type = parse(serde_json::json!({"type": "adaptive", "display": 3}));
        assert_eq!(
            wrong_type.display_mode(ThinkingDisplay::Summarized),
            ThinkingDisplay::Summarized
        );
        // Claude Code 2.1.287+ sends the `updates` beta value on interactive requests.
        let updates = parse(serde_json::json!({"type": "adaptive", "display": "updates"}));
        assert_eq!(
            updates.display_mode(ThinkingDisplay::Summarized),
            ThinkingDisplay::Updates
        );
        assert!(
            updates
                .display_mode(ThinkingDisplay::Summarized)
                .hides_reasoning()
        );
        assert!(
            omitted
                .display_mode(ThinkingDisplay::Summarized)
                .hides_reasoning()
        );
        assert!(
            !summarized
                .display_mode(ThinkingDisplay::Summarized)
                .hides_reasoning()
        );
        // A missing or invalid value takes the model's default; an explicit one wins over it.
        assert_eq!(
            missing.display_mode(ThinkingDisplay::Omitted),
            ThinkingDisplay::Omitted
        );
        assert_eq!(
            bogus.display_mode(ThinkingDisplay::Omitted),
            ThinkingDisplay::Omitted
        );
        assert_eq!(
            summarized.display_mode(ThinkingDisplay::Omitted),
            ThinkingDisplay::Summarized
        );

        assert_eq!(
            serde_json::to_value(&omitted).unwrap(),
            serde_json::json!({"type": "adaptive", "display": "omitted"})
        );
        assert_eq!(
            serde_json::to_value(&updates).unwrap(),
            serde_json::json!({"type": "adaptive", "display": "updates"})
        );
        assert_eq!(
            serde_json::to_value(&bogus).unwrap(),
            serde_json::json!({"type": "adaptive", "display":"bogus"})
        );
    }

    #[test]
    fn thinking_enabled_serializes_budget_tokens() {
        let thinking = Thinking {
            thinking_type: "enabled".to_string(),
            budget_tokens: 1234,
            display: None,
        };

        let json = serde_json::to_string(&thinking).expect("serialize thinking");

        assert!(json.contains(r#""type":"enabled""#));
        assert!(json.contains(r#""budget_tokens":1234"#));
    }

    #[test]
    fn thinking_adaptive_skips_budget_tokens_on_serialize() {
        let thinking = Thinking {
            thinking_type: "adaptive".to_string(),
            budget_tokens: 1234,
            display: None,
        };

        let json = serde_json::to_string(&thinking).expect("serialize thinking");

        assert!(json.contains(r#""type":"adaptive""#));
        assert!(!json.contains("budget_tokens"));
    }

    #[test]
    fn thinking_disabled_skips_budget_tokens_on_serialize() {
        let thinking = Thinking {
            thinking_type: "disabled".to_string(),
            budget_tokens: 1234,
            display: None,
        };

        let json = serde_json::to_string(&thinking).expect("serialize thinking");

        assert!(json.contains(r#""type":"disabled""#));
        assert!(!json.contains("budget_tokens"));
    }

    #[test]
    fn output_config_preserves_omitted_and_explicit_effort_on_the_wire_for_five_rounds() {
        for round in 0..5 {
            let omitted: OutputConfig =
                serde_json::from_str(r#"{}"#).expect("omitted effort should deserialize");
            assert_eq!(omitted.effort, None, "round {round}");
            assert_eq!(
                serde_json::to_value(&omitted).expect("serialize omitted effort"),
                serde_json::json!({}),
                "round {round}: serialization must not invent an effort"
            );

            let explicit: OutputConfig = serde_json::from_str(r#"{"effort":"high"}"#)
                .expect("explicit effort should deserialize");
            assert_eq!(explicit.effort.as_deref(), Some("high"), "round {round}");
            assert_eq!(
                serde_json::to_value(&explicit).expect("serialize explicit effort"),
                serde_json::json!({"effort": "high"}),
                "round {round}"
            );
        }
    }

    #[test]
    fn tool_input_schema_null_deserializes_as_empty_map() {
        let tool = serde_json::from_value::<Tool>(serde_json::json!({
            "name": "computer",
            "description": "Control the computer.",
            "input_schema": null
        }))
        .expect("input_schema:null should be tolerated");

        assert!(tool.input_schema.is_empty());
    }

    #[test]
    fn tool_input_schema_missing_deserializes_as_empty_map() {
        let tool = serde_json::from_value::<Tool>(serde_json::json!({
            "name": "computer",
            "description": "Control the computer."
        }))
        .expect("missing input_schema should use default");

        assert!(tool.input_schema.is_empty());
    }

    #[test]
    fn tool_input_schema_object_deserializes_normally() {
        let tool = serde_json::from_value::<Tool>(serde_json::json!({
            "name": "computer",
            "description": "Control the computer.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"}
                }
            }
        }))
        .expect("object input_schema should deserialize");

        assert_eq!(
            tool.input_schema.get("type"),
            Some(&serde_json::json!("object"))
        );
        assert!(tool.input_schema.contains_key("properties"));
    }
}

/// OutputConfig 配置
#[derive(Debug, Default, Deserialize, Serialize, Clone)]
pub struct OutputConfig {
    /// Client-selected reasoning effort. `None` means the field was omitted and must remain
    /// distinct from an explicit `high`; native Kiro routing resolves it from the authoritative
    /// model capability default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Structured output format (`{"type": "json_schema", "schema": {...}}`). Kiro has no
    /// native equivalent; the local path serves it through an internal tool
    /// (see `structured_output`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<serde_json::Value>,
}

/// Compatibility default used only by the legacy synthetic thinking prompt transport.
///
/// It is not an Anthropic request default and must never be serialized as a client-selected
/// `output_config.effort` or used in place of an authoritative Kiro schema default.
pub const LEGACY_PROMPT_COMPAT_THINKING_EFFORT: &str = "high";

impl OutputConfig {
    /// Whether this output config asks for reasoning. `format` alone is a structured output
    /// request, not a reasoning request; an empty object keeps meaning "reasoning at the model's
    /// default effort", as before `format` existed.
    pub fn requests_reasoning(&self) -> bool {
        self.effort.is_some() || self.format.is_none()
    }
}

pub fn parse_thinking_effort(effort: &str) -> Option<&'static str> {
    THINKING_EFFORT_VALUES
        .iter()
        .copied()
        .find(|candidate| *candidate == effort)
}

/// Claude Code 请求中的 metadata
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Metadata {
    /// 用户 ID，格式如: user_xxx_account__session_0b4445e1-f5be-49e1-87ce-62bbc28ad705
    pub user_id: Option<String>,
}

/// Messages 请求体
#[derive(Debug, Clone, Deserialize, Serialize)]
#[allow(dead_code)]
pub struct MessagesRequest {
    pub model: String,
    pub max_tokens: i32,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub stream: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_system"
    )]
    pub system: Option<Vec<SystemMessage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Thinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<OutputConfig>,
    /// Deprecated top-level structured output format (`structured-outputs-2025-11-13` beta);
    /// served like `output_config.format`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<serde_json::Value>,
    /// Claude Code 请求中的 metadata，包含 session 信息
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// 自定义停止序列。Kiro 无对应参数，由代理在输出侧检测并截断。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_stop_sequences"
    )]
    pub stop_sequences: Option<Vec<String>>,
    /// Context editing (`context_management.edits`). Kiro has no equivalent; a forced model mapping
    /// applies the clear edits locally before conversion. Not forwarded upstream.
    #[serde(default, skip_serializing)]
    pub context_management: Option<serde_json::Value>,
}

/// 反序列化 system 字段，支持字符串或数组格式
fn deserialize_system<'de, D>(deserializer: D) -> Result<Option<Vec<SystemMessage>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // 创建一个 visitor 来处理 string 或 array
    struct SystemVisitor;

    impl<'de> serde::de::Visitor<'de> for SystemVisitor {
        type Value = Option<Vec<SystemMessage>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a string or an array of system messages")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Some(vec![SystemMessage {
                text: value.to_string(),
                cache_control: None,
            }]))
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut messages = Vec::new();
            while let Some(msg) = seq.next_element()? {
                messages.push(msg);
            }
            Ok(if messages.is_empty() {
                None
            } else {
                Some(messages)
            })
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            serde::de::Deserialize::deserialize(deserializer)
        }
    }

    deserializer.deserialize_any(SystemVisitor)
}

/// 消息
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Message {
    pub role: String,
    /// 可以是 string 或 ContentBlock 数组
    pub content: serde_json::Value,
}

/// 系统消息
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SystemMessage {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<serde_json::Value>,
}

/// 工具定义
///
/// 支持两种格式：
/// 1. 普通工具：{ name, description, input_schema }
/// 2. WebSearch 工具：{ type: "web_search_20250305", name: "web_search", max_uses: 8 }
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Tool {
    /// 工具类型，如 "web_search_20250305"（可选，仅 WebSearch 工具）
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub tool_type: Option<String>,
    /// 工具名称
    #[serde(default)]
    pub name: String,
    /// 工具描述（普通工具必需，WebSearch 工具可选）
    #[serde(default)]
    pub description: String,
    /// 输入参数 schema（普通工具必需，WebSearch 工具无此字段）
    #[serde(default, deserialize_with = "deserialize_nullable_map")]
    pub input_schema: HashMap<String, serde_json::Value>,
    /// 最大使用次数（仅 WebSearch 工具）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i32>,
    /// 仅返回这些域名（含子域名）的结果（仅 WebSearch 工具）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// 排除这些域名（含子域名）的结果（仅 WebSearch 工具）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Prompt cache control for cacheable tool definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<serde_json::Value>,
    /// Per-member settings of a toolset entry such as `computer_toolset_20260801`
    /// (`{"zoom": {"enabled": false}}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configs: Option<serde_json::Value>,
}

/// 内容块
#[derive(Debug, Deserialize, Serialize)]
pub struct ContentBlock {
    #[serde(rename = "type")]
    pub block_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ImageSource>,
}

/// 图片数据源
#[derive(Debug, Deserialize, Serialize)]
pub struct ImageSource {
    #[serde(rename = "type")]
    pub source_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
}

// === Count Tokens 端点类型 ===

/// Token 计数请求
#[derive(Debug, Serialize, Deserialize)]
pub struct CountTokensRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_system"
    )]
    pub system: Option<Vec<SystemMessage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
}

/// Token 计数响应
#[derive(Debug, Serialize, Deserialize)]
pub struct CountTokensResponse {
    pub input_tokens: i32,
}
