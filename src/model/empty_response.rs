use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmptyResponseScenario {
    ModelAccessRestricted,
    ContentRefusal,
    UsageOnly,
    NoFrames,
    EmptyBody,
    IncompleteBody,
    MissingCompletion,
    IncompleteTool,
    ReadError,
    IdleTimeout,
    FirstOutputTimeout,
    FilteredOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmptyResponseAction {
    Retry,
    ReturnEmpty,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptyResponseRule {
    pub action: EmptyResponseAction,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default = "default_true")]
    pub force_different_credential: bool,
    #[serde(default = "default_error")]
    pub on_exhausted: EmptyResponseAction,
}

fn default_true() -> bool {
    true
}
fn default_error() -> EmptyResponseAction {
    EmptyResponseAction::Error
}

impl EmptyResponseRule {
    pub fn retry(max_retries: u32) -> Self {
        Self {
            action: EmptyResponseAction::Retry,
            max_retries,
            force_different_credential: true,
            on_exhausted: EmptyResponseAction::Error,
        }
    }

    pub fn final_action(&self, attempt: u32) -> EmptyResponseAction {
        if self.action == EmptyResponseAction::Retry && attempt > self.max_retries {
            self.on_exhausted
        } else {
            self.action
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EmptyResponsePolicy {
    pub enabled: bool,
    pub scenarios: BTreeMap<EmptyResponseScenario, EmptyResponseRule>,
}

impl Default for EmptyResponsePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            scenarios: BTreeMap::new(),
        }
    }
}

impl EmptyResponsePolicy {
    pub fn resolve(
        &self,
        scenario: EmptyResponseScenario,
        legacy: EmptyResponseRule,
    ) -> EmptyResponseRule {
        if self.enabled {
            let mut rule = self.scenarios.get(&scenario).cloned().unwrap_or(legacy);
            if self.scenarios.contains_key(&scenario) {
                rule.max_retries = rule.max_retries.min(10);
            }
            if rule.on_exhausted == EmptyResponseAction::Retry {
                rule.on_exhausted = EmptyResponseAction::Error;
            }
            if scenario == EmptyResponseScenario::ContentRefusal
                && rule.action == EmptyResponseAction::Retry
            {
                rule.action = EmptyResponseAction::Error;
            }
            rule
        } else {
            legacy
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        for (scenario, rule) in &self.scenarios {
            if rule.max_retries > 10 {
                return Err("空回场景额外重试次数不能超过 10".into());
            }
            if rule.on_exhausted == EmptyResponseAction::Retry {
                return Err("空回耗尽动作只能是报错或返回空回".into());
            }
            if *scenario == EmptyResponseScenario::ContentRefusal
                && rule.action == EmptyResponseAction::Retry
            {
                return Err("内容分类拒答保留原终态；模型访问受限使用独立场景".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_retries_are_bounded_and_exhaustion_is_terminal() {
        let rule = EmptyResponseRule::retry(2);
        assert_eq!(rule.final_action(1), EmptyResponseAction::Retry);
        assert_eq!(rule.final_action(2), EmptyResponseAction::Retry);
        assert_eq!(rule.final_action(3), EmptyResponseAction::Error);
        assert_eq!(
            EmptyResponseRule::retry(0).final_action(1),
            EmptyResponseAction::Error
        );
    }

    #[test]
    fn switch_and_missing_scenarios_keep_existing_behaviour() {
        let mut policy = EmptyResponsePolicy::default();
        let legacy = EmptyResponseRule::retry(1);
        assert_eq!(
            policy.resolve(EmptyResponseScenario::NoFrames, legacy.clone()),
            legacy
        );
        let mut override_rule = EmptyResponseRule::retry(0);
        override_rule.action = EmptyResponseAction::ReturnEmpty;
        policy
            .scenarios
            .insert(EmptyResponseScenario::NoFrames, override_rule.clone());
        assert_eq!(
            policy.resolve(EmptyResponseScenario::NoFrames, legacy.clone()),
            override_rule
        );
        policy.enabled = false;
        assert_eq!(
            policy.resolve(EmptyResponseScenario::NoFrames, legacy.clone()),
            legacy
        );
    }

    #[test]
    fn rejects_unbounded_and_content_refusal_retry() {
        let mut policy = EmptyResponsePolicy::default();
        policy.scenarios.insert(
            EmptyResponseScenario::ContentRefusal,
            EmptyResponseRule::retry(1),
        );
        assert!(policy.validate().is_err());
        policy.scenarios.clear();
        policy.scenarios.insert(
            EmptyResponseScenario::UsageOnly,
            EmptyResponseRule::retry(11),
        );
        assert!(policy.validate().is_err());
        policy.scenarios.insert(
            EmptyResponseScenario::UsageOnly,
            EmptyResponseRule {
                on_exhausted: EmptyResponseAction::Retry,
                ..EmptyResponseRule::retry(1)
            },
        );
        assert!(policy.validate().is_err());
    }
}
