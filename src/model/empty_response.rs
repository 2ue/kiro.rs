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
    NonStreamMissingCompletion,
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
    #[serde(skip)]
    pub(crate) needs_legacy_migration: bool,
}

impl Default for EmptyResponsePolicy {
    fn default() -> Self {
        Self::from_legacy(true, 6, 2, true, true, true)
    }
}

pub fn legacy_empty_response_policy() -> EmptyResponsePolicy {
    EmptyResponsePolicy {
        enabled: true,
        scenarios: BTreeMap::new(),
        needs_legacy_migration: true,
    }
}

impl EmptyResponsePolicy {
    pub fn from_legacy(
        enabled: bool,
        attempts: u32,
        usage_attempts: u32,
        idle: bool,
        read: bool,
        status: bool,
    ) -> Self {
        use EmptyResponseScenario as S;
        let mut scenarios = BTreeMap::new();
        for scenario in [
            S::UsageOnly,
            S::NoFrames,
            S::EmptyBody,
            S::IncompleteBody,
            S::MissingCompletion,
            S::NonStreamMissingCompletion,
            S::IncompleteTool,
            S::ReadError,
            S::IdleTimeout,
            S::FirstOutputTimeout,
            S::FilteredOutput,
            S::ModelAccessRestricted,
            S::ContentRefusal,
        ] {
            let attempts = if scenario == S::UsageOnly {
                usage_attempts
            } else {
                attempts
            };
            let mut rule = EmptyResponseRule::retry(attempts.clamp(1, 100).saturating_sub(1));
            let allowed = match scenario {
                S::IdleTimeout | S::FirstOutputTimeout => idle,
                S::ReadError => read,
                _ => status,
            };
            if !enabled || !allowed {
                rule.action = EmptyResponseAction::Error;
            }
            if scenario == S::ModelAccessRestricted {
                rule = EmptyResponseRule::retry(1);
                if !enabled || !status {
                    rule.action = EmptyResponseAction::Error;
                }
            }
            if matches!(scenario, S::FilteredOutput | S::NonStreamMissingCompletion) {
                rule.action = EmptyResponseAction::Error;
                rule.max_retries = 0;
            }
            if scenario == S::ContentRefusal {
                rule.action = EmptyResponseAction::ReturnEmpty;
                rule.max_retries = 0;
                rule.force_different_credential = false;
            }
            scenarios.insert(scenario, rule);
        }
        Self {
            enabled,
            scenarios,
            needs_legacy_migration: false,
        }
    }

    pub fn resolve(
        &self,
        scenario: EmptyResponseScenario,
        _legacy: EmptyResponseRule,
    ) -> EmptyResponseRule {
        let mut rule = self.scenarios.get(&scenario).cloned().unwrap_or_else(|| {
            Self::default()
                .scenarios
                .remove(&scenario)
                .expect("all empty response scenarios have defaults")
        });
        rule.max_retries = rule.max_retries.min(99);
        if rule.on_exhausted == EmptyResponseAction::Retry {
            rule.on_exhausted = EmptyResponseAction::Error;
        }
        if scenario == EmptyResponseScenario::ContentRefusal
            && rule.action == EmptyResponseAction::Retry
        {
            rule.action = EmptyResponseAction::Error;
        }
        if !self.enabled && scenario != EmptyResponseScenario::ContentRefusal {
            rule.action = EmptyResponseAction::Error;
        }
        rule
    }

    pub fn validate(&self) -> Result<(), String> {
        for (scenario, rule) in &self.scenarios {
            if rule.max_retries > 99 {
                return Err("空回场景额外重试次数不能超过 99".into());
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
    fn explicit_rules_are_authoritative_and_master_off_never_falls_back() {
        let mut policy = EmptyResponsePolicy::from_legacy(true, 4, 2, false, true, true);
        assert_eq!(
            policy
                .resolve(EmptyResponseScenario::NoFrames, EmptyResponseRule::retry(9))
                .max_retries,
            3
        );
        assert_eq!(
            policy
                .resolve(
                    EmptyResponseScenario::IdleTimeout,
                    EmptyResponseRule::retry(9)
                )
                .action,
            EmptyResponseAction::Error
        );
        policy.enabled = false;
        assert_eq!(
            policy
                .resolve(EmptyResponseScenario::NoFrames, EmptyResponseRule::retry(9))
                .action,
            EmptyResponseAction::Error
        );
    }

    #[test]
    fn migrated_disabled_policy_does_not_enable_new_qualification_retry() {
        let policy = EmptyResponsePolicy::from_legacy(false, 6, 2, true, true, true);
        assert!(!policy.enabled);
        assert_eq!(
            policy.scenarios[&EmptyResponseScenario::ModelAccessRestricted].action,
            EmptyResponseAction::Error
        );
        assert_eq!(
            EmptyResponsePolicy::default().scenarios[&EmptyResponseScenario::FilteredOutput].action,
            EmptyResponseAction::Error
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
            EmptyResponseRule::retry(100),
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
