pub use crate::models::id::normalize_model_id;
pub use crate::models::support::{ModelFilterMode, normalize_supported_models};
#[cfg(test)]
pub use crate::platform::claude::model_support::expand_claude_supported_model_variants;

#[cfg(test)]
pub use crate::models::support::model_is_supported_by_list;

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn thinking_and_1m_suffixes_schedule_on_the_base_model_catalog() {
        let catalog = vec![
            "claude-sonnet-4-6".to_string(),
            "claude-sonnet-5".to_string(),
            "claude-sonnet-5-5".to_string(),
            "claude-opus-4-8".to_string(),
            "claude-opus-5-5".to_string(),
            "claude-fable-5".to_string(),
            "claude-fable-5-1".to_string(),
            "claude-haiku-5-5".to_string(),
            "claude-haiku-4-5-20251001".to_string(),
        ];
        for candidate in [
            "claude-sonnet-4-6-thinking",
            "claude-sonnet-4-6[1m]",
            "claude-sonnet-4-6-thinking[1m]",
            "claude-sonnet-4-6[1m]-thinking",
            "claude-sonnet-5-thinking",
            "claude-sonnet-5[1m]",
            "claude-sonnet-5-5-thinking",
            "claude-sonnet-5-5[1m]-thinking",
            "claude-opus-4-8-thinking",
            "claude-opus-4-8[1m]",
            "claude-opus-5-5-thinking",
            "claude-opus-5-5-thinking[1m]",
            "claude-fable-5-thinking",
            "claude-fable-5[1m]-thinking",
            "claude-fable-5-1-thinking",
            "claude-fable-5-1[1m]-thinking",
            "claude-haiku-5-5-thinking",
            "claude-haiku-5-5[1m]-thinking",
            "claude-haiku-4-5-thinking",
            "claude-haiku-4-5-20251001-thinking",
            "claude-haiku-4-5[1m]",
        ] {
            assert!(
                model_is_supported_by_list(&catalog, &[Some(candidate)]),
                "{candidate} should match the base model catalog"
            );
        }
        for candidate in ["claude-opus-4-7-thinking", "claude-sonnet-4-5[1m]"] {
            assert!(!model_is_supported_by_list(&catalog, &[Some(candidate)]));
        }
    }

    #[test]
    fn normalizes_supported_models() {
        assert_eq!(
            normalize_supported_models(vec![
                " Claude-Sonnet-4 ".to_string(),
                "".to_string(),
                "claude-sonnet-4".to_string(),
                "claude-haiku-4".to_string(),
            ]),
            vec!["claude-sonnet-4", "claude-haiku-4"]
        );
    }

    #[test]
    fn expands_pool_claude_models_to_common_official_request_forms() {
        assert_eq!(
            expand_claude_supported_model_variants(vec![
                "claude-sonnet-4-5".to_string(),
                "claude-opus-4-8".to_string(),
                "auto".to_string(),
            ]),
            vec!["claude-sonnet-4-5", "claude-opus-4-8",]
        );
    }

    #[test]
    fn expands_dated_claude_models_back_to_short_forms() {
        assert_eq!(
            expand_claude_supported_model_variants(vec![
                "claude-sonnet-4-5-20250929".to_string(),
                "claude-3-5-haiku-20241022".to_string(),
            ]),
            vec![
                "claude-sonnet-4-5-20250929",
                "claude-sonnet-4-5",
                "claude-3-5-haiku-20241022",
                "claude-3-5-haiku",
            ]
        );
    }

    #[test]
    fn expands_thinking_suffix_without_family_fallback() {
        assert_eq!(
            expand_claude_supported_model_variants(vec![
                "claude-opus-4-8-thinking".to_string(),
                "claude-sonnet-5".to_string(),
            ]),
            vec!["claude-opus-4-8-thinking", "claude-sonnet-5",]
        );
    }

    #[test]
    fn empty_supported_models_allows_any_model() {
        assert!(model_is_supported_by_list(&[], &[Some("anything")]));
        let listed = vec!["claude-haiku-4-5".to_string()];
        assert!(model_is_supported_by_list(&listed, &[None]));
        assert!(model_is_supported_by_list(&listed, &[Some("  ")]));
        assert!(!model_is_supported_by_list(
            &listed,
            &[Some("claude-opus-4-8")]
        ));
    }

    #[test]
    fn supported_models_exact_match_any_candidate() {
        let models = vec![" Claude-Sonnet-4 ".to_string()];
        assert!(model_is_supported_by_list(
            &models,
            &[Some("client-alias"), Some("Claude-Sonnet-4")]
        ));
        assert!(!model_is_supported_by_list(
            &models,
            &[Some("claude-haiku-4"), None]
        ));
    }

    #[test]
    fn supported_models_match_version_equivalent_claude_aliases() {
        assert!(model_is_supported_by_list(
            &["claude-opus-4-8".to_string()],
            &[Some("claude-opus-4-8")]
        ));
        assert!(model_is_supported_by_list(
            &["claude-opus-4-8".to_string()],
            &[Some("claude-opus-4-8")]
        ));
    }

    #[test]
    fn supported_models_match_explicit_anthropic_date_aliases() {
        assert!(model_is_supported_by_list(
            &["claude-sonnet-4-20250514".to_string()],
            &[Some("claude-sonnet-4")]
        ));
        assert!(model_is_supported_by_list(
            &["claude-sonnet-4".to_string()],
            &[Some("claude-sonnet-4-20250514")]
        ));
    }

    #[test]
    fn supported_models_match_thinking_and_dated_sonnet_haiku_aliases() {
        assert!(model_is_supported_by_list(
            &["claude-sonnet-4-5-20250929".to_string()],
            &[Some("claude-sonnet-4-5-thinking")]
        ));
        assert!(model_is_supported_by_list(
            &["claude-haiku-4-5-thinking".to_string()],
            &[Some("claude-haiku-4-5-20251001")]
        ));
    }

    #[test]
    fn supported_models_do_not_use_family_fallback() {
        assert!(!model_is_supported_by_list(
            &["claude-sonnet-4-6".to_string()],
            &[Some("claude-sonnet-4-5")]
        ));
        assert!(!model_is_supported_by_list(
            &["claude-opus-4-8".to_string()],
            &[Some("claude-sonnet-4-6")]
        ));
    }

    #[test]
    fn dotted_models_are_exact_only_and_never_generate_dash_variants() {
        for (dotted, dashed) in [
            ("claude-sonnet-4.5", "claude-sonnet-4-5"),
            ("claude-opus-5.5", "claude-opus-5-5"),
            ("claude-3.5-haiku", "claude-3-5-haiku"),
        ] {
            assert!(!model_is_supported_by_list(
                &[dotted.to_string()],
                &[Some(dashed)]
            ));
            assert!(!model_is_supported_by_list(
                &[dashed.to_string()],
                &[Some(dotted)]
            ));
            assert!(model_is_supported_by_list(
                &[dotted.to_string()],
                &[Some(dotted)]
            ));
            assert_eq!(
                expand_claude_supported_model_variants([dotted.to_string()]),
                vec![dotted]
            );
            assert!(
                expand_claude_supported_model_variants([dashed.to_string()])
                    .iter()
                    .all(|m| !m.contains('.'))
            );
        }
    }
}
