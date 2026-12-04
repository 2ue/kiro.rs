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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThinkingPolicyRule {
    pub id: String,
    pub route: String,
    pub model: String,
    pub mode: ThinkingMode,
    pub display: ThinkingVisibility,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThinkingPolicyConfig {
    pub rules: Vec<ThinkingPolicyRule>,
}
impl ThinkingPolicyConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.rules.len() > 64 {
            return Err("思考策略最多64条".into());
        }
        let mut ids = std::collections::HashSet::new();
        for rule in &self.rules {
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
    pub fn hides(&self, route: &str, model: &str, global: bool) -> bool {
        global
            || self
                .resolve(route, model)
                .is_some_and(|r| r.display == ThinkingVisibility::ForceHide)
    }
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
}
