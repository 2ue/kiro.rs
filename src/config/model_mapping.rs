#[allow(unused_imports)]
use super::*;

/// 请求模型解析策略。
///
/// `compatible` 保持当前 Claude Code 兼容行为：允许 `sonnet`、`opus`、
/// `default` 等短别名，也允许把同 family 的旧版/未来模型名映射到当前
/// 上游 上游可用模型。`alias_only` 只允许精确模型和显式别名，不做
/// 宽松 family 归一化。`exact_only` 只允许模型能力目录里的精确模型 ID。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelResolutionMode {
    Compatible,
    AliasOnly,
    ExactOnly,
}

impl Default for ModelResolutionMode {
    fn default() -> Self {
        Self::Compatible
    }
}

impl ModelResolutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compatible => "compatible",
            Self::AliasOnly => "alias_only",
            Self::ExactOnly => "exact_only",
        }
    }

    pub fn allows_family_fallback(self) -> bool {
        matches!(self, Self::Compatible)
    }
}

/// 模型映射规则类型。
///
/// `version_equivalent` 表示同一上游小版本的不同写法，例如
/// `claude-opus-4-5-20251101` -> `claude-opus-4-5`。`alias` 表示短别名或显式别名，
/// 例如 `sonnet` -> 当前可用 Sonnet。`fallback` 表示兜底规则，只在精确和
/// 版本等价都没有命中后生效。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelMappingRuleKind {
    VersionEquivalent,
    Alias,
    Fallback,
}

impl Default for ModelMappingRuleKind {
    fn default() -> Self {
        Self::Alias
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelMappingRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub kind: ModelMappingRuleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ModelMappingRule {
    pub fn normalized(mut self) -> Option<Self> {
        self.source = self.source.trim().to_ascii_lowercase();
        self.target = self.target.trim().to_ascii_lowercase();
        self.note = self
            .note
            .and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string()));
        (!self.source.is_empty() && !self.target.is_empty()).then_some(self)
    }
}

/// 模型映射配置。
///
/// 解析顺序固定为：显式映射 -> 上游模型列表精确匹配 -> 后缀兼容 ->
/// 同版本格式兼容 -> 自动别名/同族跨版本 -> 可选跨族兜底 -> 透传。
/// 关闭 `enabled` 后，规则和自动兼容解析都不生效；关闭自动规则且规则列表为空时，
/// 未精确匹配的模型会直接透传给上游。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelMappingConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_generate_rules: bool,
    /// 允许已知 Claude 模型在同族内跨小版本解析到当前可用模型。
    ///
    /// 例如请求一个已下线的 dated Sonnet 4，目录只有 Sonnet 4.5 时，
    /// 可以选择将请求解析到 4.5。关闭后仍保留同版本的日期别名兼容。
    #[serde(default = "default_true")]
    pub allow_version_fallback: bool,
    /// 允许在请求模型所属族完全没有可用模型时跨 Claude 族兜底。
    ///
    /// 默认关闭，避免 Sonnet/Opus/Haiku 之间静默改变能力语义。
    #[serde(default)]
    pub allow_cross_family_fallback: bool,
    #[serde(default)]
    pub rules: Vec<ModelMappingRule>,
}

impl Default for ModelMappingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_generate_rules: true,
            allow_version_fallback: true,
            allow_cross_family_fallback: false,
            rules: Vec::new(),
        }
    }
}

impl ModelMappingConfig {
    pub fn normalized(mut self) -> Self {
        self.rules = self
            .rules
            .into_iter()
            .filter_map(ModelMappingRule::normalized)
            .collect();
        self
    }
}
