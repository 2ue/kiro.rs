//! 强制模型收敛配置。
//!
//! 打开后，所有 Claude 模型请求在入口按规则改写为配置的目标模型（默认 Haiku 4.5），
//! 对外仍以客户端请求的模型（外显模型）表现。与 `modelMapping` 的兼容解析相互独立：
//! 改写后的目标模型交给现有解析器，调度、冷却、转换沿用现状。默认关闭。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::config::reported_usage_path_matches;

pub const DEFAULT_FORCED_HAIKU_TARGET: &str = "claude-haiku-4-5";

/// sub2api 的 Claude 列表，加上已有外显型号及 Haiku 5.5 兼容名称。
pub const DEFAULT_FORCED_LISTED_MODELS: &[&str] = &[
    "claude-3-5-sonnet-20241022",
    "claude-3-5-sonnet-20240620",
    "claude-3-5-haiku-20241022",
    "claude-3-7-sonnet-20250219",
    "claude-sonnet-4-20250514",
    "claude-opus-4-20250514",
    "claude-opus-4-1-20250805",
    "claude-sonnet-4-5-20250929",
    "claude-haiku-4-5-20251001",
    "claude-opus-4-5-20251101",
    "claude-opus-4-6",
    "claude-opus-4-7",
    "claude-opus-4-8",
    "claude-opus-5",
    "claude-sonnet-4-6",
    "claude-sonnet-5",
    "claude-fable-5-1",
    "claude-fable-5",
    "claude-fable-5-2",
    "claude-haiku-4-5",
    "claude-haiku-5-5",
    "claude-opus-4-5",
    "claude-opus-5-5",
    "claude-sonnet-4-5",
    "claude-sonnet-5-5",
];

fn default_listed_models() -> Vec<String> {
    DEFAULT_FORCED_LISTED_MODELS
        .iter()
        .map(|model| (*model).to_string())
        .collect()
}

fn default_true() -> bool {
    true
}

fn default_target() -> String {
    DEFAULT_FORCED_HAIKU_TARGET.to_string()
}

fn normalize_target(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    if model.starts_with("claude-") {
        model.replace('.', "-")
    } else {
        model
    }
}

fn default_rules() -> Vec<ForcedModelRule> {
    Vec::new()
}

/// 一条收敛规则：外显模型的族命中 `families` 时改发到 `target`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForcedModelRule {
    #[serde(default)]
    pub families: Vec<String>,
    #[serde(default)]
    pub target: String,
}

/// 单个路由的覆盖；未设置的字段沿用全局值。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForcedModelRouteOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForcedImageRoutingConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_target")]
    pub target: String,
    #[serde(default = "default_true")]
    pub only_when_unsupported: bool,
    /// 空列表沿用单目标配置；候选顺序完全由管理员指定。
    #[serde(default)]
    pub candidates: Vec<ForcedImageCandidate>,
    /// 仅这些明确配置的模型被视作纯文本；未配置不限制输入类型。
    #[serde(default)]
    pub text_only_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForcedImageCandidate {
    pub model: String,
    /// 默认不要求账号目录；启用后只使用明确支持该模型的账号。
    #[serde(default)]
    pub require_explicit_support: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ForcedCredentialTarget {
    pub model: String,
    pub rank: usize,
    pub require_explicit_support: bool,
}

impl Default for ForcedImageRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target: default_target(),
            only_when_unsupported: true,
            candidates: Vec::new(),
            text_only_models: Vec::new(),
        }
    }
}

/// 上下文退避参数。窗口取目标模型目录中的 `maxInputTokens`，没有时按 200K。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForcedContextBackoffConfig {
    /// 预算安全余量比例。
    #[serde(default = "default_safety_margin_ratio")]
    pub safety_margin_ratio: f64,
    /// 预留输出的下限。
    #[serde(default = "default_min_reserved_output_tokens")]
    pub min_reserved_output_tokens: i32,
    /// 清理旧工具结果时保留原文的最近条数。
    #[serde(default = "default_keep_recent_tool_results")]
    pub keep_recent_tool_results: usize,
    /// 清理边界的推进步长（tokens），相邻请求在同一步长内得到相同的处理结果。
    #[serde(default = "default_step_tokens")]
    pub step_tokens: i32,
    /// 预留输出的上限。Kiro 不接收 max_tokens，实际输出很少超过 32K；按客户端的 128K 预留会让
    /// 可用输入只剩窗口的六成多。
    #[serde(default = "default_max_reserved_output_tokens")]
    pub max_reserved_output_tokens: i32,
    /// 摘要检查点：超出预算时把早期对话浓缩成一段记录，而不是直接删掉（关闭时只用硬裁剪）。
    #[serde(default = "default_true")]
    pub summary_enabled: bool,
    /// 估算值超过 `预算 × 该比例` 时在后台预先生成下一个检查点。
    #[serde(default = "default_summary_precompact_ratio")]
    pub summary_precompact_ratio: f64,
    /// 新检查点让 [首条消息 + 摘要 + 尾部] 落到 `预算 × 该比例` 以下。
    #[serde(default = "default_summary_target_ratio")]
    pub summary_target_ratio: f64,
    /// 同步等待摘要的上限（秒），超时就本次走硬裁剪，摘要在后台继续完成。
    #[serde(default = "default_summary_timeout_secs")]
    pub summary_timeout_secs: u64,
    /// 上游仍判定输入过长时，按 `本次预算 × 该比例` 重新裁剪再发一次；同一会话后续请求沿用
    /// 缩小后的预算，不再先失败一次。
    #[serde(default = "default_retry_budget_ratio")]
    pub retry_budget_ratio: f64,
    /// 请求超出预算时，工具定义最多占预算的比例；超出就分级压缩工具描述和参数说明。
    #[serde(default = "default_tool_budget_ratio")]
    pub tool_budget_ratio: f64,
    /// 服务端重新裁剪后上游仍判定输入过长时，对客户端的答复。
    #[serde(default)]
    pub too_long_response: ForcedTooLongResponse,
}

/// 服务端退避用尽、上游仍判定输入过长时对客户端的答复。两种都不带 token 数字，不暴露服务窗口。
///
/// Claude Code 只要错误文本里有 `prompt is too long` 就会自动压缩（不看状态码，也不要求带数字；
/// `N tokens > M maximum` 只用来估算压缩请求自身超长时每次多裁多少），其他主流客户端也按这句
/// 识别上下文超限。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ForcedTooLongResponse {
    /// 400 `prompt is too long`：客户端自动压缩上下文后重发。
    #[default]
    PromptTooLong,
    /// 529 overloaded（旧行为）：客户端当成临时错误原样重试，同样的输入会一直失败。
    Overloaded,
}

fn default_safety_margin_ratio() -> f64 {
    0.05
}

fn default_min_reserved_output_tokens() -> i32 {
    8_000
}

fn default_keep_recent_tool_results() -> usize {
    8
}

fn default_step_tokens() -> i32 {
    50_000
}

fn default_max_reserved_output_tokens() -> i32 {
    32_000
}

fn default_summary_precompact_ratio() -> f64 {
    0.75
}

fn default_summary_target_ratio() -> f64 {
    0.45
}

fn default_summary_timeout_secs() -> u64 {
    120
}

fn default_retry_budget_ratio() -> f64 {
    0.65
}

fn default_tool_budget_ratio() -> f64 {
    0.3
}

impl Default for ForcedContextBackoffConfig {
    fn default() -> Self {
        Self {
            safety_margin_ratio: default_safety_margin_ratio(),
            min_reserved_output_tokens: default_min_reserved_output_tokens(),
            keep_recent_tool_results: default_keep_recent_tool_results(),
            step_tokens: default_step_tokens(),
            max_reserved_output_tokens: default_max_reserved_output_tokens(),
            summary_enabled: true,
            summary_precompact_ratio: default_summary_precompact_ratio(),
            summary_target_ratio: default_summary_target_ratio(),
            summary_timeout_secs: default_summary_timeout_secs(),
            retry_budget_ratio: default_retry_budget_ratio(),
            tool_budget_ratio: default_tool_budget_ratio(),
            too_long_response: ForcedTooLongResponse::default(),
        }
    }
}

impl ForcedContextBackoffConfig {
    fn normalized(mut self) -> Self {
        if !self.safety_margin_ratio.is_finite() {
            self.safety_margin_ratio = default_safety_margin_ratio();
        }
        self.safety_margin_ratio = self.safety_margin_ratio.clamp(0.0, 0.5);
        self.min_reserved_output_tokens = self.min_reserved_output_tokens.clamp(1_024, 64_000);
        self.keep_recent_tool_results = self.keep_recent_tool_results.clamp(1, 64);
        self.step_tokens = self.step_tokens.clamp(1_000, 500_000);
        self.max_reserved_output_tokens = self
            .max_reserved_output_tokens
            .clamp(self.min_reserved_output_tokens, 64_000);
        if !self.summary_precompact_ratio.is_finite() {
            self.summary_precompact_ratio = default_summary_precompact_ratio();
        }
        if !self.summary_target_ratio.is_finite() {
            self.summary_target_ratio = default_summary_target_ratio();
        }
        self.summary_precompact_ratio = self.summary_precompact_ratio.clamp(0.3, 0.95);
        self.summary_target_ratio = self
            .summary_target_ratio
            .clamp(0.2, (self.summary_precompact_ratio - 0.1).max(0.2));
        self.summary_timeout_secs = self.summary_timeout_secs.clamp(5, 300);
        if !self.retry_budget_ratio.is_finite() {
            self.retry_budget_ratio = default_retry_budget_ratio();
        }
        self.retry_budget_ratio = self.retry_budget_ratio.clamp(0.3, 0.95);
        if !self.tool_budget_ratio.is_finite() {
            self.tool_budget_ratio = default_tool_budget_ratio();
        }
        self.tool_budget_ratio = self.tool_budget_ratio.clamp(0.05, 1.0);
        self
    }
}

/// 一条知识条目：用户本轮文字命中 `topics` 时，把 `fact` 作为当轮上下文提供给模型。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForcedKnowledgeEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 关键词（大小写不敏感，中英文均可）。
    #[serde(default)]
    pub topics: Vec<String>,
    /// `en` / `zh`；空表示不限语言。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default)]
    pub fact: String,
}

impl ForcedKnowledgeEntry {
    fn normalized(mut self) -> Option<Self> {
        self.id = self.id.trim().to_string();
        self.topics = self
            .topics
            .into_iter()
            .map(|topic| topic.trim().to_lowercase())
            .filter(|topic| !topic.is_empty())
            .collect();
        self.locale = self
            .locale
            .map(|locale| locale.trim().to_ascii_lowercase())
            .filter(|locale| !locale.is_empty());
        self.fact = self.fact.trim().to_string();
        (!self.topics.is_empty() && !self.fact.is_empty()).then_some(self)
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ForcedThinkingDisplay {
    Summarized,
    Omitted,
    #[default]
    Model,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForcedModelMappingConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_rules")]
    pub rules: Vec<ForcedModelRule>,
    /// 规则都没命中的 Claude 模型（含短别名）改发到这里。
    #[serde(default = "default_target")]
    pub default_target: String,
    /// 强制收敛开启时 /v1/models 公布的名称；不限制请求可用的兼容名称。
    #[serde(default = "default_listed_models")]
    pub listed_models: Vec<String>,
    #[serde(default)]
    pub path_overrides: BTreeMap<String, ForcedModelRouteOverride>,
    /// 单个外显模型的精确覆盖，优先于模型族规则和默认目标。
    #[serde(default)]
    pub model_overrides: BTreeMap<String, String>,
    /// 调用方请求什么模型就真的跑什么模型，一律不改写。
    ///
    /// 打开后强制收敛整体让路：不收敛模型、不注入身份卡、不改 thinking 语义，`/v1/models`
    /// 按上游真实目录展示。用于按外显模型做归因验证，或希望完全透传的部署。优先级高于
    /// `enabled`、`rules`、`modelOverrides` 和 `defaultTarget`。
    #[serde(default)]
    pub display_as_requested: bool,
    /// 非 Claude 外显名（`glm-5`、`deepseek-3.2` 等）也按收敛配置处理。
    ///
    /// 默认开启：只要强制收敛生效，任何外显模型都落到规则或默认目标上，不会因为名字不是
    /// Claude 就直通上游。响应里的 model 字段仍然回显调用方传来的名字。关掉后这类名字原样
    /// 放行。
    #[serde(default = "default_true")]
    pub converge_unknown_models: bool,
    #[serde(default)]
    pub image_routing: ForcedImageRoutingConfig,
    #[serde(default)]
    pub context_backoff: ForcedContextBackoffConfig,
    /// 外显模型为 Opus 5.5 且思考隐藏时，把工具调用之前的文字作为 thinking 块下发。
    #[serde(default = "default_true")]
    pub interleaved_text_as_thinking: bool,
    #[serde(default)]
    pub default_thinking_enabled: bool,
    #[serde(default)]
    pub default_thinking_display: ForcedThinkingDisplay,
    /// 用户问到相关话题时提供的知识条目；为空时使用内置条目。
    #[serde(default)]
    pub knowledge: Vec<ForcedKnowledgeEntry>,
}

impl Default for ForcedModelMappingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            rules: default_rules(),
            default_target: default_target(),
            listed_models: default_listed_models(),
            path_overrides: BTreeMap::new(),
            model_overrides: BTreeMap::new(),
            display_as_requested: false,
            converge_unknown_models: true,
            image_routing: ForcedImageRoutingConfig::default(),
            context_backoff: ForcedContextBackoffConfig::default(),
            interleaved_text_as_thinking: true,
            default_thinking_enabled: false,
            default_thinking_display: ForcedThinkingDisplay::Model,
            knowledge: Vec::new(),
        }
    }
}

impl ForcedModelMappingConfig {
    pub fn normalized(mut self) -> Self {
        self.rules = self
            .rules
            .into_iter()
            .filter_map(|mut rule| {
                rule.target = normalize_target(&rule.target);
                rule.families = rule
                    .families
                    .into_iter()
                    .map(|family| family.trim().to_ascii_lowercase())
                    .filter(|family| !family.is_empty())
                    .collect();
                rule.families.dedup();
                (!rule.target.is_empty() && !rule.families.is_empty()).then_some(rule)
            })
            .collect();
        self.default_target = normalize_target(&self.default_target);
        if self.default_target.is_empty() {
            self.default_target = default_target();
        }
        let mut seen = std::collections::BTreeSet::new();
        self.listed_models = self
            .listed_models
            .into_iter()
            .map(|model| model.trim().to_ascii_lowercase().replace('.', "-"))
            .filter(|model| !model.is_empty() && seen.insert(model.clone()))
            .collect();
        self.path_overrides = self
            .path_overrides
            .into_iter()
            .filter_map(|(path, value)| {
                let path = path.trim().trim_end_matches('/').to_string();
                let path = if path.is_empty() {
                    "/".to_string()
                } else if path.starts_with('/') {
                    path
                } else {
                    format!("/{path}")
                };
                (value != ForcedModelRouteOverride::default()).then_some((path, value))
            })
            .collect();
        self.model_overrides = self
            .model_overrides
            .into_iter()
            .filter_map(|(model, target)| {
                let model = model.trim().to_ascii_lowercase().replace('.', "-");
                let target = normalize_target(&target);
                (!model.is_empty() && !target.is_empty()).then_some((model, target))
            })
            .collect();
        self.context_backoff = self.context_backoff.normalized();
        self.image_routing.target =
            crate::model::model_identity::canonical_model_id(&self.image_routing.target);
        if self.image_routing.target.is_empty() {
            self.image_routing.target = default_target();
        }
        self.image_routing.text_only_models =
            crate::model::model_support::normalize_supported_models(
                self.image_routing.text_only_models,
            );
        let mut seen_candidates = std::collections::BTreeSet::new();
        self.image_routing.candidates = self
            .image_routing
            .candidates
            .into_iter()
            .filter_map(|mut candidate| {
                candidate.model =
                    crate::model::model_identity::canonical_model_id(&candidate.model);
                (!candidate.model.is_empty() && seen_candidates.insert(candidate.model.clone()))
                    .then_some(candidate)
            })
            .take(16)
            .collect();
        self.knowledge = self
            .knowledge
            .into_iter()
            .filter_map(ForcedKnowledgeEntry::normalized)
            .collect();
        self
    }

    /// 强制收敛是否作用于 `endpoint`：最长匹配的路由覆盖优先，否则取全局开关。
    pub fn applies_to(&self, endpoint: &str) -> bool {
        if self.display_as_requested {
            return false;
        }
        self.path_overrides
            .iter()
            .filter(|(prefix, _)| reported_usage_path_matches(prefix, endpoint))
            .filter_map(|(prefix, route)| route.enabled.map(|enabled| (prefix.len(), enabled)))
            .max_by_key(|(len, _)| *len)
            .map(|(_, enabled)| enabled)
            .unwrap_or(self.enabled)
    }

    /// 是否有任何路由开启了强制收敛（用于模型列表等无路由上下文的口径）。
    pub fn any_route_enabled(&self) -> bool {
        if self.display_as_requested {
            return false;
        }
        self.enabled
            || self
                .path_overrides
                .values()
                .any(|route| route.enabled == Some(true))
    }

    /// 配置里出现的全部目标模型（去重）。
    pub fn targets(&self) -> Vec<String> {
        let mut targets: Vec<String> = self
            .rules
            .iter()
            .map(|rule| rule.target.clone())
            .chain(self.model_overrides.values().cloned())
            .chain(std::iter::once(self.default_target.clone()))
            .chain(
                (self.image_routing.enabled && self.image_routing.candidates.is_empty())
                    .then(|| self.image_routing.target.clone()),
            )
            .chain(
                self.image_routing
                    .candidates
                    .iter()
                    .filter(|_| self.image_routing.enabled)
                    .map(|candidate| candidate.model.clone()),
            )
            .collect();
        targets.sort();
        targets.dedup();
        targets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_routing_is_opt_in_and_only_enabled_targets_join_validation() {
        let defaults: ForcedModelMappingConfig = serde_json::from_str("{}").unwrap();
        assert!(!defaults.image_routing.enabled);
        assert!(defaults.image_routing.only_when_unsupported);
        let mut config = defaults;
        config.image_routing.target = " Custom-Vision ".into();
        assert!(!config.targets().contains(&" Custom-Vision ".into()));
        config.image_routing.enabled = true;
        let config = config.normalized();
        assert_eq!(config.image_routing.target, "custom-vision");
        assert!(config.targets().contains(&"custom-vision".into()));
        let restored: ForcedModelMappingConfig =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(restored, config);
    }

    #[test]
    fn thinking_defaults_survive_missing_fields_and_explicit_legacy_policy() {
        let defaults: ForcedModelMappingConfig = serde_json::from_str("{}").unwrap();
        assert!(!defaults.default_thinking_enabled);
        assert_eq!(
            defaults.default_thinking_display,
            ForcedThinkingDisplay::Model
        );
        let legacy: ForcedModelMappingConfig = serde_json::from_str(
            r#"{"defaultThinkingEnabled":false,"defaultThinkingDisplay":"model"}"#,
        )
        .unwrap();
        assert!(!legacy.default_thinking_enabled);
        assert_eq!(
            legacy.default_thinking_display,
            ForcedThinkingDisplay::Model
        );
        assert_eq!(
            serde_json::from_value::<ForcedModelMappingConfig>(
                serde_json::to_value(&legacy).unwrap()
            )
            .unwrap(),
            legacy
        );
        assert!(
            serde_json::from_str::<ForcedModelMappingConfig>(
                r#"{"defaultThinkingDisplay":"invalid"}"#,
            )
            .is_err()
        );
    }

    #[test]
    fn defaults_are_off_and_route_every_model_to_haiku() {
        let config = ForcedModelMappingConfig::default();
        assert!(!config.enabled);
        assert!(!config.applies_to("/v1/messages"));
        assert!(config.rules.is_empty());
        assert_eq!(config.default_target, DEFAULT_FORCED_HAIKU_TARGET);
        assert!(config.model_overrides.is_empty());
        assert!(config.interleaved_text_as_thinking);
    }

    #[test]
    fn missing_field_deserializes_to_defaults() {
        let config: ForcedModelMappingConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(config, ForcedModelMappingConfig::default());
        let config: ForcedModelMappingConfig = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(config.enabled);
        assert_eq!(config.rules, default_rules());
    }

    #[test]
    fn listed_models_migrate_normalize_and_preserve_explicit_empty() {
        let old: ForcedModelMappingConfig = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(old.listed_models, default_listed_models());
        assert_eq!(old.listed_models.len(), 25);
        let config: ForcedModelMappingConfig = serde_json::from_str(
            r#"{"listedModels":[" Claude-Haiku-5.5 ","claude-haiku-5-5","", "claude-opus-4-5-20251101"]}"#,
        ).unwrap();
        let config = config.normalized();
        assert_eq!(
            config.listed_models,
            ["claude-haiku-5-5", "claude-opus-4-5-20251101"]
        );
        let round_trip: ForcedModelMappingConfig =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(round_trip, config);
        let empty: ForcedModelMappingConfig =
            serde_json::from_str(r#"{"listedModels":[]}"#).unwrap();
        assert!(empty.normalized().listed_models.is_empty());
    }

    #[test]
    fn longest_route_override_wins() {
        let mut config = ForcedModelMappingConfig {
            enabled: true,
            ..ForcedModelMappingConfig::default()
        };
        config.path_overrides.insert(
            "/cc".to_string(),
            ForcedModelRouteOverride {
                enabled: Some(false),
            },
        );
        config.path_overrides.insert(
            "/cc/v1/messages".to_string(),
            ForcedModelRouteOverride {
                enabled: Some(true),
            },
        );
        let config = config.normalized();
        assert!(config.applies_to("/v1/messages"));
        assert!(!config.applies_to("/cc/v1/models"));
        assert!(config.applies_to("/cc/v1/messages/count_tokens"));
        assert!(config.applies_to("/cc/v1/messages"));
        // A prefix only matches on a path-segment boundary.
        assert!(config.applies_to("/ccx/v1/messages"));
    }

    #[test]
    fn route_override_can_enable_a_single_route_while_global_is_off() {
        let mut config = ForcedModelMappingConfig::default();
        config.path_overrides.insert(
            "dfcache/eco".to_string(),
            ForcedModelRouteOverride {
                enabled: Some(true),
            },
        );
        let config = config.normalized();
        assert!(config.applies_to("/dfcache/eco/v1/messages"));
        assert!(!config.applies_to("/v1/messages"));
        assert!(config.any_route_enabled());
    }

    #[test]
    fn normalization_drops_empty_rules_and_entries() {
        let config = ForcedModelMappingConfig {
            rules: vec![
                ForcedModelRule {
                    families: vec![" Opus ".to_string(), "".to_string()],
                    target: " Claude-Sonnet-4-5 ".to_string(),
                },
                ForcedModelRule {
                    families: vec![],
                    target: "claude-haiku-4-5".to_string(),
                },
            ],
            default_target: "  ".to_string(),
            model_overrides: BTreeMap::from([(
                " Claude-Opus-5.5 ".to_string(),
                " Claude-Haiku-4.5 ".to_string(),
            )]),
            knowledge: vec![
                ForcedKnowledgeEntry {
                    id: "a".to_string(),
                    enabled: true,
                    topics: vec![" Opus 5.5 ".to_string()],
                    locale: Some(" EN ".to_string()),
                    fact: " fact ".to_string(),
                },
                ForcedKnowledgeEntry {
                    id: "b".to_string(),
                    enabled: true,
                    topics: vec![],
                    locale: None,
                    fact: "no topics".to_string(),
                },
            ],
            ..ForcedModelMappingConfig::default()
        }
        .normalized();
        assert_eq!(config.rules.len(), 1);
        assert_eq!(config.rules[0].families, vec!["opus"]);
        assert_eq!(config.rules[0].target, "claude-sonnet-4-5");
        assert_eq!(config.default_target, DEFAULT_FORCED_HAIKU_TARGET);
        assert_eq!(
            config.model_overrides.get("claude-opus-5-5"),
            Some(&"claude-haiku-4-5".to_string())
        );
        assert_eq!(config.knowledge.len(), 1);
        assert_eq!(config.knowledge[0].topics, vec!["opus 5.5"]);
        assert_eq!(config.knowledge[0].locale.as_deref(), Some("en"));
        assert_eq!(config.knowledge[0].fact, "fact");
    }

    #[test]
    fn non_claude_target_ids_survive_all_config_paths_and_json_round_trips() {
        for target in [
            "qwen3-coder-next",
            "claude-haiku-5-5",
            "deepseek-3.2",
            "minimax-m2.5",
            "minimax-m2.1",
            "glm-4",
            "glm-5",
        ] {
            let config = ForcedModelMappingConfig {
                default_target: format!(" {} ", target.to_ascii_uppercase()),
                rules: vec![ForcedModelRule {
                    families: vec!["sonnet".into()],
                    target: target.into(),
                }],
                model_overrides: BTreeMap::from([("claude-opus-5.5".into(), target.into())]),
                ..Default::default()
            }
            .normalized();
            assert_eq!(config.default_target, target);
            assert_eq!(config.rules[0].target, target);
            assert_eq!(config.model_overrides["claude-opus-5-5"], target);
            assert_eq!(config.targets(), vec![target.to_string()]);
            let restored: ForcedModelMappingConfig =
                serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
            assert_eq!(restored.normalized(), config);
        }
    }

    #[test]
    fn backoff_values_are_clamped() {
        let config = ForcedModelMappingConfig {
            context_backoff: ForcedContextBackoffConfig {
                safety_margin_ratio: f64::NAN,
                min_reserved_output_tokens: 1,
                keep_recent_tool_results: 0,
                step_tokens: 1,
                max_reserved_output_tokens: 1,
                summary_enabled: true,
                summary_precompact_ratio: f64::NAN,
                summary_target_ratio: 5.0,
                summary_timeout_secs: 0,
                retry_budget_ratio: 2.0,
                tool_budget_ratio: f64::NAN,
                too_long_response: ForcedTooLongResponse::Overloaded,
            },
            ..ForcedModelMappingConfig::default()
        }
        .normalized();
        assert_eq!(config.context_backoff.safety_margin_ratio, 0.05);
        assert_eq!(config.context_backoff.min_reserved_output_tokens, 1_024);
        assert_eq!(config.context_backoff.keep_recent_tool_results, 1);
        assert_eq!(config.context_backoff.step_tokens, 1_000);
        assert_eq!(config.context_backoff.max_reserved_output_tokens, 1_024);
        assert_eq!(config.context_backoff.summary_precompact_ratio, 0.75);
        assert_eq!(config.context_backoff.summary_target_ratio, 0.65);
        assert_eq!(config.context_backoff.summary_timeout_secs, 5);
        assert_eq!(config.context_backoff.retry_budget_ratio, 0.95);
        assert_eq!(config.context_backoff.tool_budget_ratio, 0.3);
        assert_eq!(
            config.context_backoff.too_long_response,
            ForcedTooLongResponse::Overloaded
        );
    }

    #[test]
    fn too_long_response_defaults_to_prompt_too_long_and_parses_snake_case() {
        let config: ForcedContextBackoffConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(
            config.too_long_response,
            ForcedTooLongResponse::PromptTooLong
        );
        assert_eq!(config.retry_budget_ratio, 0.65);
        assert_eq!(config.tool_budget_ratio, 0.3);
        let config: ForcedContextBackoffConfig =
            serde_json::from_str(r#"{"tooLongResponse":"overloaded","retryBudgetRatio":0.5}"#)
                .unwrap();
        assert_eq!(config.too_long_response, ForcedTooLongResponse::Overloaded);
        assert_eq!(config.retry_budget_ratio, 0.5);
        assert_eq!(
            serde_json::to_value(ForcedTooLongResponse::PromptTooLong).unwrap(),
            serde_json::json!("prompt_too_long")
        );
    }

    #[test]
    fn targets_are_deduplicated() {
        let config = ForcedModelMappingConfig::default();
        assert_eq!(
            config.targets(),
            vec![DEFAULT_FORCED_HAIKU_TARGET.to_string()]
        );
    }
}
