use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningExtractionMode {
    #[default]
    Explicit,
    Extended,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ReasoningExtractionGuard {
    pub enabled: bool,
    pub mode: ReasoningExtractionMode,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_policy_defaults_round_trips_and_rejects_unknown_modes() {
        let old: crate::model::config::Config = serde_json::from_str("{}").unwrap();
        assert!(!old.force_hide_thinking);
        assert_eq!(
            old.reasoning_extraction_guard,
            ReasoningExtractionGuard::default()
        );
        let mut config = old;
        config.force_hide_thinking = true;
        config.reasoning_extraction_guard = ReasoningExtractionGuard {
            enabled: true,
            mode: ReasoningExtractionMode::Extended,
        };
        let wire = serde_json::to_value(&config).unwrap();
        assert_eq!(wire["forceHideThinking"], true);
        assert_eq!(wire["reasoningExtractionGuard"]["mode"], "extended");
        let restored: crate::model::config::Config = serde_json::from_value(wire).unwrap();
        assert!(restored.force_hide_thinking);
        assert_eq!(
            restored.reasoning_extraction_guard,
            config.reasoning_extraction_guard
        );
        assert!(serde_json::from_str::<ReasoningExtractionGuard>(r#"{"mode":"keyword"}"#).is_err());
    }
}
