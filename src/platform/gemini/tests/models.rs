use super::*;
use crate::config::{ModelMappingRule, ModelMappingRuleKind};

#[test]
fn gemini_exact_models_never_expand_claude_aliases_or_versions() {
    let rules = GeminiModelRules;
    let available = vec!["models/Gemini-2.5-pro".into(), "claude-sonnet-4-6".into()];
    let mapping = ModelMappingConfig::default();
    for requested in ["gemini-2.0-pro", "gemini-2.5-pro-thinking", "sonnet"] {
        let resolution = rules.resolve(
            requested,
            &available,
            ModelResolutionMode::ExactOnly,
            &mapping,
        );
        assert_eq!(resolution.upstream_model, None);
        assert_eq!(
            rules.support_variants(requested),
            vec![requested.to_string()]
        );
    }
    assert_eq!(
        rules
            .resolve(
                " models/GEMINI-2.5-pro ",
                &available,
                ModelResolutionMode::ExactOnly,
                &mapping
            )
            .upstream_model,
        Some("gemini-2.5-pro".into())
    );
}

#[test]
fn gemini_global_mapping_does_not_change_normalized_request_or_exact_only_availability() {
    let rules = GeminiModelRules;
    let mapping = ModelMappingConfig {
        enabled: true,
        rules: vec![ModelMappingRule {
            enabled: true,
            source: "models/Alias".into(),
            target: "models/Target".into(),
            kind: ModelMappingRuleKind::Alias,
            note: None,
        }],
        ..Default::default()
    };
    for available in [vec!["alias".into()], vec!["target".into()]] {
        let exact = rules.resolve(
            " models/ALIAS ",
            &available,
            ModelResolutionMode::ExactOnly,
            &mapping,
        );
        assert_eq!(
            exact.upstream_model,
            available
                .contains(&"alias".to_string())
                .then(|| "alias".into())
        );
        let compatible = rules.resolve(
            " models/ALIAS ",
            &available,
            ModelResolutionMode::Compatible,
            &mapping,
        );
        assert_eq!(compatible.upstream_model, Some("alias".into()));
    }
}
