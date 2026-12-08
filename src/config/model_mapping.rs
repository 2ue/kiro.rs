#[allow(unused_imports)]
use super::*;

/// 映射规则上的分类标注。
///
/// 只是给人看的标签，不影响匹配：规则一律按来源模型名精确匹配（忽略大小写和首尾空格）。
/// 保留三个取值是为了让旧配置和已保存的账号规则照常读入。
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
    /// 来源名转小写用于匹配；目标名只去首尾空格、保留大小写，映射后原样发给上游。
    pub fn normalized(mut self) -> Option<Self> {
        self.source = self.source.trim().to_ascii_lowercase();
        self.target = self.target.trim().to_string();
        self.note = self
            .note
            .and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string()));
        (!self.source.is_empty() && !self.target.is_empty()).then_some(self)
    }
}

/// 全局模型映射。
///
/// 只有显式规则：请求里的模型名与某条启用规则的来源名相同，就换成该规则的目标名；没有命中就保持原名。
/// 不做任何自动转换（短别名、带日期与不带日期互换、`-thinking` / `[1m]` 后缀、同族或跨族兜底都没有）。
/// 旧配置里的 `autoGenerateRules`、`allowVersionFallback`、`allowCrossFamilyFallback` 读入时忽略。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelMappingConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<ModelMappingRule>,
}

impl Default for ModelMappingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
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

    /// 请求模型名命中的显式规则目标；`model` 需已转小写去空格。总开关关闭或没有命中时返回 `None`。
    pub fn target_for(&self, model: &str) -> Option<&str> {
        if !self.enabled || model.is_empty() {
            return None;
        }
        self.rules.iter().find_map(|rule| {
            let target = rule.target.trim();
            (rule.enabled && !target.is_empty() && rule.source.trim().eq_ignore_ascii_case(model))
                .then_some(target)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(source: &str, target: &str, enabled: bool) -> ModelMappingRule {
        ModelMappingRule {
            enabled,
            source: source.to_string(),
            target: target.to_string(),
            kind: ModelMappingRuleKind::default(),
            note: None,
        }
    }

    /// 旧配置里的解析模式和自动规则开关读入时忽略，再保存时不会写回去；规则本身照常保留。
    #[test]
    fn legacy_resolution_mode_and_auto_rule_switches_are_ignored_when_loading() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        assert!(value.get("modelResolutionMode").is_none());
        value["modelResolutionMode"] = serde_json::json!("exact_only");
        value["modelMapping"] = serde_json::json!({
            "enabled": true,
            "autoGenerateRules": true,
            "allowVersionFallback": false,
            "allowCrossFamilyFallback": true,
            "rules": [
                {"source": " Claude-Opus-5 ", "target": " Claude-Opus-5-5 ", "kind": "fallback", "note": "  "},
                {"source": "", "target": "dropped"},
                {"source": "dropped", "target": " "}
            ]
        });
        let config: Config = serde_json::from_value(value).unwrap();
        let mapping = config.model_mapping.clone().normalized();
        assert!(mapping.enabled);
        assert_eq!(mapping.rules.len(), 1);
        // 来源名转小写用于匹配；目标名只去空格，大小写原样保留。
        assert_eq!(mapping.rules[0].source, "claude-opus-5");
        assert_eq!(mapping.rules[0].target, "Claude-Opus-5-5");
        assert_eq!(mapping.rules[0].kind, ModelMappingRuleKind::Fallback);
        assert_eq!(mapping.rules[0].note, None);

        let saved = serde_json::to_value(&config).unwrap();
        assert!(saved.get("modelResolutionMode").is_none());
        for removed in [
            "autoGenerateRules",
            "allowVersionFallback",
            "allowCrossFamilyFallback",
        ] {
            assert!(saved["modelMapping"].get(removed).is_none(), "{removed}");
        }
    }

    #[test]
    fn default_mapping_is_enabled_and_has_no_rules() {
        let mapping = ModelMappingConfig::default();
        assert!(mapping.enabled);
        assert!(mapping.rules.is_empty());
        assert_eq!(mapping.target_for("claude-opus-5"), None);
        let parsed: ModelMappingConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, mapping);
    }

    #[test]
    fn target_for_takes_the_first_enabled_rule_with_the_exact_source() {
        let mapping = ModelMappingConfig {
            enabled: true,
            rules: vec![
                rule("claude-opus-5", "disabled-target", false),
                rule(" Claude-Opus-5 ", "  ", true),
                rule("CLAUDE-OPUS-5", " First-Target ", true),
                rule("claude-opus-5", "second-target", true),
            ],
        };
        assert_eq!(mapping.target_for("claude-opus-5"), Some("First-Target"));
        for other in [
            "claude-opus-5-thinking",
            "claude-opus-5[1m]",
            "claude-opus-5-20260101",
            "claude-opus",
            "opus",
            "",
        ] {
            assert_eq!(mapping.target_for(other), None, "{other}");
        }
        let disabled = ModelMappingConfig {
            enabled: false,
            ..mapping
        };
        assert_eq!(disabled.target_for("claude-opus-5"), None);
    }
}
