use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingMode {
    #[default]
    FollowUser,
    ForceOn,
    ForceOff,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingVisibility {
    #[default]
    FollowUser,
    ForceShow,
    ForceHide,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingComputationDefault {
    Preserve,
    #[default]
    Official,
    Enabled,
    Disabled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingDisplayDefault {
    Preserve,
    #[default]
    Official,
    Summarized,
    Omitted,
    Updates,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingBudgetMode {
    Preserve,
    #[default]
    Official,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ThinkingBudgetDefault {
    Mode(ThinkingBudgetMode),
    Tokens(u32),
}
impl Default for ThinkingBudgetDefault {
    fn default() -> Self {
        Self::Mode(ThinkingBudgetMode::Official)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThinkingDefaults {
    pub computation: ThinkingComputationDefault,
    pub display: ThinkingDisplayDefault,
    pub budget_tokens: ThinkingBudgetDefault,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThinkingDefaultsPatch {
    pub computation: Option<ThinkingComputationDefault>,
    pub display: Option<ThinkingDisplayDefault>,
    pub budget_tokens: Option<ThinkingBudgetDefault>,
}
impl ThinkingDefaultsPatch {
    fn apply(self, defaults: ThinkingDefaults) -> ThinkingDefaults {
        ThinkingDefaults {
            computation: self.computation.unwrap_or(defaults.computation),
            display: self.display.unwrap_or(defaults.display),
            budget_tokens: self.budget_tokens.unwrap_or(defaults.budget_tokens),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThinkingOverrides {
    pub mode: ThinkingMode,
    pub display: ThinkingVisibility,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThinkingPolicyRule {
    pub id: String,
    pub route: String,
    pub model: String,
    pub mode: ThinkingMode,
    pub display: ThinkingVisibility,
    pub defaults: Option<ThinkingDefaultsPatch>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThinkingPolicyConfig {
    pub defaults: Option<ThinkingDefaults>,
    pub overrides: ThinkingOverrides,
    pub rules: Vec<ThinkingPolicyRule>,
}
impl ThinkingPolicyConfig {
    pub fn with_legacy_forced_defaults(
        mut self,
        forced: &crate::model::forced_model_mapping::ForcedModelMappingConfig,
    ) -> Self {
        if self.defaults.is_none() && forced.enabled {
            use crate::model::forced_model_mapping::ForcedThinkingDisplay;
            self.defaults = Some(ThinkingDefaults {
                computation: if forced.default_thinking_enabled {
                    ThinkingComputationDefault::Enabled
                } else {
                    ThinkingComputationDefault::Official
                },
                display: match forced.default_thinking_display {
                    ForcedThinkingDisplay::Summarized => ThinkingDisplayDefault::Summarized,
                    ForcedThinkingDisplay::Omitted => ThinkingDisplayDefault::Omitted,
                    ForcedThinkingDisplay::Model => ThinkingDisplayDefault::Official,
                },
                ..Default::default()
            });
        }
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(defaults) = self.defaults {
            validate_defaults(&defaults)?;
        }
        if self.rules.len() > 64 {
            return Err("思考策略最多64条".into());
        }
        let mut ids = std::collections::HashSet::new();
        for rule in &self.rules {
            if let Some(defaults) = &rule.defaults {
                validate_defaults(&defaults.apply(self.defaults.unwrap_or_default()))?;
            }
            if rule.id.trim().is_empty() || rule.id.len() > 80 || !ids.insert(&rule.id) {
                return Err("思考策略ID必须唯一且长度1至80字节".into());
            }
            if (!rule.route.is_empty() && !rule.route.starts_with('/')) || rule.route.len() > 256 {
                return Err("思考策略路由必须为空或以/开头的前缀".into());
            }
            if rule.model.len() > 128
                || rule.model.trim_end_matches('*').contains('*')
                || rule.model.ends_with("**")
            {
                return Err("模型只支持精确名称或末尾*前缀".into());
            }
        }
        Ok(())
    }
    pub fn resolve(&self, route: &str, model: &str) -> Option<&ThinkingPolicyRule> {
        let (model, _) = crate::anthropic::model_capabilities::strip_model_compat_suffixes(model);
        self.rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| {
                let route_prefix = rule.route.trim_end_matches('/');
                let route_match = route_prefix.is_empty()
                    || route == route_prefix
                    || route
                        .strip_prefix(route_prefix)
                        .is_some_and(|tail| tail.starts_with('/'));
                let pattern = crate::model::model_identity::canonical_model_id(&rule.model);
                route_match
                    && (pattern.is_empty()
                        || pattern == "*"
                        || pattern == model
                        || pattern
                            .strip_suffix('*')
                            .is_some_and(|p| model.starts_with(p)))
            })
            .max_by_key(|(index, rule)| {
                (
                    rule.route.trim_end_matches('/').len(),
                    !rule.model.is_empty() && !rule.model.ends_with('*'),
                    rule.model.trim_end_matches('*').len(),
                    *index,
                )
            })
            .map(|(_, rule)| rule)
    }
    pub fn effective(&self, route: &str, model: &str) -> (ThinkingDefaults, ThinkingOverrides) {
        let global_defaults = self.defaults.unwrap_or_default();
        match self.resolve(route, model) {
            Some(rule) => (
                rule.defaults
                    .map(|patch| patch.apply(global_defaults))
                    .unwrap_or(global_defaults),
                ThinkingOverrides {
                    mode: rule.mode,
                    display: rule.display,
                },
            ),
            None => (global_defaults, self.overrides),
        }
    }

    pub fn preserves_computation(&self, route: &str, model: &str) -> bool {
        let (defaults, overrides) = self.effective(route, model);
        defaults.computation == ThinkingComputationDefault::Preserve
            && overrides.mode == ThinkingMode::FollowUser
    }

    pub fn preserves_budget(&self, route: &str, model: &str) -> bool {
        let (defaults, overrides) = self.effective(route, model);
        defaults.budget_tokens == ThinkingBudgetDefault::Mode(ThinkingBudgetMode::Preserve)
            && overrides.mode == ThinkingMode::FollowUser
    }

    pub fn hides(&self, route: &str, model: &str, global: bool) -> bool {
        global || self.effective(route, model).1.display == ThinkingVisibility::ForceHide
    }
}

fn validate_defaults(defaults: &ThinkingDefaults) -> Result<(), String> {
    if let ThinkingBudgetDefault::Tokens(tokens) = defaults.budget_tokens
        && !(1024..=i32::MAX as u32).contains(&tokens)
    {
        return Err("默认推理预算必须在1024至2147483647之间".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rule(id: &str, route: &str, model: &str, mode: ThinkingMode) -> ThinkingPolicyRule {
        ThinkingPolicyRule {
            id: id.into(),
            route: route.into(),
            model: model.into(),
            mode,
            ..Default::default()
        }
    }
    #[test]
    fn model_identity_thinking_rules_accept_legacy_spelling_and_both_suffix_orders() {
        let config = ThinkingPolicyConfig {
            rules: vec![
                rule("exact", "", "claude-opus-4.5", ThinkingMode::ForceOn),
                rule("non-claude", "", "minimax-m2.5", ThinkingMode::ForceOff),
            ],
            ..Default::default()
        };
        for model in [
            "claude-opus-4-5",
            "claude-opus-4.5-thinking[1m]",
            "claude-opus-4-5[1m]-thinking",
        ] {
            assert_eq!(config.resolve("/v1/messages", model).unwrap().id, "exact");
        }
        assert!(config.resolve("/v1/messages", "claude-opus-4-6").is_none());
        assert!(config.resolve("/v1/messages", "minimax-m2-5").is_none());
    }

    #[test]
    fn thinking_policy_specificity_boundaries_and_validation() {
        let config = ThinkingPolicyConfig {
            rules: vec![
                rule("global", "", "", ThinkingMode::ForceOff),
                rule("family", "/cc", "claude-sonnet-*", ThinkingMode::ForceOn),
                rule(
                    "exact",
                    "/cc",
                    "claude-sonnet-4-6",
                    ThinkingMode::FollowUser,
                ),
            ],
            ..Default::default()
        };
        config.validate().unwrap();
        assert_eq!(
            config
                .resolve("/cc/v1/messages", "CLAUDE-SONNET-4-6-thinking")
                .unwrap()
                .id,
            "exact"
        );
        assert_eq!(
            config
                .resolve("/cc/v1/messages", "claude-sonnet-5-5")
                .unwrap()
                .id,
            "family"
        );
        assert_eq!(
            config
                .resolve("/ccc/v1/messages", "claude-sonnet-4-6")
                .unwrap()
                .id,
            "global"
        );
        assert_eq!(
            config
                .resolve("/ha/v1/messages", "claude-opus-5")
                .unwrap()
                .id,
            "global"
        );
        let mut bad = config.clone();
        bad.rules[0].model = "中文模型".into();
        bad.validate().unwrap();
        bad.rules[0].model = "cl*ude".into();
        assert!(bad.validate().is_err());
        bad.rules[0] = bad.rules[1].clone();
        assert!(bad.validate().is_err());
        assert!(config.hides("/cc/v1/messages", "claude-sonnet-4-6", true));
    }
    #[test]
    fn partial_rule_defaults_inherit_and_global_overrides_are_explicit() {
        let config: ThinkingPolicyConfig = serde_json::from_value(serde_json::json!({
            "defaults":{"computation":"preserve","display":"omitted","budgetTokens":4096},
            "overrides":{"mode":"force_on","display":"force_hide"},
            "rules":[{"id":"route","route":"/cc","model":"claude-opus-*","defaults":{"display":"summarized"},"mode":"follow_user","display":"follow_user"}]
        })).unwrap();
        config.validate().unwrap();
        let (defaults, overrides) = config.effective("/cc/v1/messages", "claude-opus-5-5");
        assert_eq!(defaults.computation, ThinkingComputationDefault::Preserve);
        assert_eq!(defaults.budget_tokens, ThinkingBudgetDefault::Tokens(4096));
        assert_eq!(defaults.display, ThinkingDisplayDefault::Summarized);
        assert_eq!(overrides.mode, ThinkingMode::FollowUser);
        assert_eq!(
            config.effective("/v1/messages", "claude-opus-5-5").1.mode,
            ThinkingMode::ForceOn
        );
        let invalid: ThinkingPolicyConfig =
            serde_json::from_value(serde_json::json!({"defaults":{"budgetTokens":10}})).unwrap();
        assert!(invalid.validate().is_err());
    }
    #[test]
    fn explicit_new_preserve_defaults_override_legacy_forced_defaults() {
        let forced = crate::model::forced_model_mapping::ForcedModelMappingConfig {
            enabled: true,
            default_thinking_enabled: true,
            default_thinking_display:
                crate::model::forced_model_mapping::ForcedThinkingDisplay::Summarized,
            ..Default::default()
        };
        let migrated = ThinkingPolicyConfig::default().with_legacy_forced_defaults(&forced);
        assert_eq!(
            migrated
                .effective("/v1/messages", "claude-opus-5-5")
                .0
                .display,
            ThinkingDisplayDefault::Summarized
        );
        let explicit: ThinkingPolicyConfig=serde_json::from_value(serde_json::json!({"defaults":{"computation":"preserve","display":"preserve","budgetTokens":"preserve"}})).unwrap();
        let retained = explicit.with_legacy_forced_defaults(&forced);
        assert_eq!(
            retained
                .effective("/v1/messages", "claude-opus-5-5")
                .0
                .display,
            ThinkingDisplayDefault::Preserve
        );
    }
}
