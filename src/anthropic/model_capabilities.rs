pub use crate::models::catalog::*;
pub use crate::models::resolution::*;
pub use crate::platform::claude::models::{SEED_SOURCE, strip_model_compat_suffixes};

#[cfg(test)]
use crate::config::{ModelMappingConfig, ModelMappingRuleKind, ModelResolutionMode};
#[cfg(test)]
use crate::platform::claude::models::{MODEL_LISTING_ALIASES, seed_model_capabilities};

use crate::anthropic::types::Model;
use crate::platform::claude::models::{
    model_created_at, standard_listing_id, standardize_model_listing,
};
use std::collections::HashMap;

impl ModelCapabilitiesCatalog {
    pub fn anthropic_models(&self) -> Vec<Model> {
        let status = self.status();
        let mut models = HashMap::new();
        for item in status.models {
            let created = model_created_at(&item.model);
            let max_tokens = item.max_output_tokens.unwrap_or(64_000).max(1);
            let max_input_tokens = item.max_input_tokens.filter(|tokens| *tokens > 0);
            models.insert(
                item.model.clone(),
                Model {
                    listed: item.listed,
                    id: item.model,
                    object: "model".to_string(),
                    created,
                    created_at: crate::anthropic::types::model_created_at_rfc3339(created),
                    owned_by: "anthropic".to_string(),
                    display_name: item.display_name,
                    model_type: "model".to_string(),
                    max_tokens,
                    max_input_tokens,
                    context_window: max_input_tokens,
                },
            );
        }
        let mut models: Vec<Model> = models.into_values().collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));
        models
    }

    /// Claude Code protocol `/v1/models` listing: Claude models only under their Anthropic
    /// hyphenated ids (never 上游's dotted ids), without aliases or `-thinking` / `[1m]`
    /// variants. Explicit upstream IDs remain opaque request models.
    pub fn standard_anthropic_models(&self) -> Vec<Model> {
        standardize_model_listing(
            self.anthropic_models()
                .into_iter()
                .filter(|model| model.listed)
                .collect(),
        )
    }

    /// Looks up one listed model. Accepts the listed id as well as request-side spellings
    /// (aliases, `-thinking` / `[1m]` variants) and returns the listed entry
    /// they resolve to; unknown models return `None`.
    pub fn standard_anthropic_model(&self, requested_model: &str) -> Option<Model> {
        let models = self.standard_anthropic_models();
        let requested = normalize_model_id(requested_model);
        let (base, _) = strip_model_compat_suffixes(&requested);
        let direct = [requested.clone(), base.clone()];
        if let Some(model) = direct
            .iter()
            .find_map(|id| models.iter().find(|model| &model.id == id))
        {
            return Some(model.clone());
        }
        let upstream_ids = self
            .status()
            .models
            .into_iter()
            .map(|item| item.model)
            .collect::<Vec<_>>();
        let resolution = resolve_model_with_catalog(&base, &upstream_ids);
        if resolution.source == ModelResolutionSource::Unsupported {
            return None;
        }
        // A pass-through of an unknown name resolves to itself, which is not listed.
        let listing_id = standard_listing_id(resolution.upstream_model.as_deref()?)?;
        models.into_iter().find(|model| model.id == listing_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_alignment_adds_missing_and_drops_stale_seed_derivatives_only() {
        let mut status = ModelCapabilitiesStatus {
            available: true,
            source: SEED_SOURCE.to_string(),
            model_count: 0,
            last_synced_at: None,
            last_error: None,
            models: vec![
                // 旧种子派生条目：应删
                ModelCapabilityItem {
                    listed: true,
                    model: "claude-opus-4-6-thinking".into(),
                    display_name: "x".into(),
                    description: None,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    supports_prompt_caching: None,
                    supported_input_types: vec![],
                    source: Some(SEED_SOURCE.into()),
                },
                ModelCapabilityItem {
                    listed: true,
                    model: "claude-opus-4.6".into(),
                    display_name: "x".into(),
                    description: None,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    supports_prompt_caching: None,
                    supported_input_types: vec![],
                    source: Some(SEED_SOURCE.into()),
                },
                // 手动加的 thinking 变体：不动
                ModelCapabilityItem {
                    listed: true,
                    model: "claude-opus-4-6-thinking-custom".into(),
                    display_name: "x".into(),
                    description: None,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    supports_prompt_caching: None,
                    supported_input_types: vec![],
                    source: Some(MANUAL_SOURCE.into()),
                },
                // 用户把 listed 关掉的种子项：保留且不覆盖
                ModelCapabilityItem {
                    listed: false,
                    model: "claude-opus-4-8".into(),
                    display_name: "Claude Opus 4.8".into(),
                    description: None,
                    max_input_tokens: Some(1),
                    max_output_tokens: Some(1),
                    supports_prompt_caching: None,
                    supported_input_types: vec![],
                    source: Some(SEED_SOURCE.into()),
                },
            ],
        };
        let (added, removed) = status.merge_missing_seed_models();
        assert_eq!(
            removed,
            vec![
                "claude-opus-4-6-thinking".to_string(),
                "claude-opus-4.6".to_string()
            ]
        );
        assert!(added.contains(&"claude-fable-5-1".to_string()));
        assert!(!added.contains(&"claude-opus-4-8".to_string()));
        let opus = status
            .models
            .iter()
            .find(|m| m.model == "claude-opus-4-8")
            .unwrap();
        assert!(!opus.listed, "用户关掉的 listed 不能被种子覆盖");
        assert_eq!(opus.max_input_tokens, Some(1));
        assert!(
            status
                .models
                .iter()
                .any(|m| m.model == "claude-opus-4-6-thinking-custom")
        );
        assert_eq!(status.model_count, status.models.len());
        // 幂等
        let (added2, removed2) = status.merge_missing_seed_models();
        assert!(added2.is_empty() && removed2.is_empty());
    }

    #[test]
    fn seed_includes_opus_4_8_as_one_m_context_model() {
        let catalog = ModelCapabilitiesCatalog::new();
        let opus = catalog
            .status()
            .models
            .into_iter()
            .find(|model| model.model == "claude-opus-4-8")
            .expect("seed should include claude-opus-4-8");

        assert_eq!(opus.max_input_tokens, Some(1_000_000));
        assert_eq!(opus.max_output_tokens, Some(128_000));

        let exposed = catalog
            .anthropic_models()
            .into_iter()
            .find(|model| model.id == "claude-opus-4-8")
            .expect("models endpoint should expose claude-opus-4-8");
        assert_eq!(exposed.max_input_tokens, Some(1_000_000));
        assert_eq!(exposed.context_window, Some(1_000_000));
    }

    #[test]
    fn fresh_catalog_does_not_dispatch_against_seed_model_ids() {
        let catalog = ModelCapabilitiesCatalog::new();
        let resolution = catalog.resolve_model("sonnet");
        assert_eq!(resolution.source, ModelResolutionSource::PassThrough);
        assert_eq!(resolution.upstream_model.as_deref(), Some("sonnet"));

        let dated = catalog.resolve_model("claude-sonnet-4-20250514");
        assert_eq!(dated.source, ModelResolutionSource::PassThrough);
        assert_eq!(
            dated.upstream_model.as_deref(),
            Some("claude-sonnet-4-20250514")
        );
    }

    #[test]
    fn resolver_maps_legacy_dated_models_to_seeded_pool_models() {
        let models = seed_model_capabilities()
            .into_iter()
            .map(|item| item.model)
            .collect::<Vec<_>>();

        // 家族归一取同大版本里最接近的小版本：sonnet-4 的旧日期 id 落到 4-5（种子横杠写法）。
        let sonnet = resolve_model_with_catalog("claude-sonnet-4-20250514", &models);
        assert_eq!(sonnet.upstream_model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(sonnet.source, ModelResolutionSource::FamilyNormalized);

        // 3.x 没有同大版本候选，按最接近版本落到 4-5。
        let old_sonnet = resolve_model_with_catalog("claude-3-5-sonnet-20241022", &models);
        assert_eq!(
            old_sonnet.upstream_model.as_deref(),
            Some("claude-sonnet-4-5")
        );

        let opus = resolve_model_with_catalog("claude-opus-4-1-20250805", &models);
        assert_eq!(opus.upstream_model.as_deref(), Some("claude-opus-4-5"));
    }

    #[test]
    fn resolver_passes_unknown_family_through_without_mapping_match() {
        let models = seed_model_capabilities()
            .into_iter()
            .map(|item| item.model)
            .collect::<Vec<_>>();

        let result = resolve_model_with_catalog("gpt-4o", &models);
        assert_eq!(result.source, ModelResolutionSource::PassThrough);
        assert_eq!(result.upstream_model.as_deref(), Some("gpt-4o"));
    }

    #[test]
    fn resolver_preserves_supported_thinking_model_when_only_compat_suffix_is_added() {
        let models = seed_model_capabilities()
            .into_iter()
            .map(|item| item.model)
            .collect::<Vec<_>>();

        // 种子不再列 -thinking 变体：带后缀的请求解析到基础模型，thinking 由请求参数承载。
        let result = resolve_model_with_catalog("claude-opus-4-7-thinking[1m]", &models);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-opus-4-7"));

        let alternate = resolve_model_with_catalog("claude-opus-4-7[1m]-thinking", &models);
        assert_eq!(alternate.upstream_model.as_deref(), Some("claude-opus-4-7"));

        let sonnet = resolve_model_with_catalog("claude-sonnet-4-6-thinking", &models);
        assert_eq!(sonnet.upstream_model.as_deref(), Some("claude-sonnet-4-6"));
    }

    #[test]
    fn resolver_falls_back_to_base_model_when_thinking_variant_is_not_available() {
        let models = vec!["claude-sonnet-4-6".to_string()];

        let result = resolve_model_with_catalog("claude-sonnet-4-6-thinking", &models);

        assert_eq!(result.source, ModelResolutionSource::Alias);
        assert_eq!(result.requested_model, "claude-sonnet-4-6-thinking");
        assert_eq!(result.upstream_model.as_deref(), Some("claude-sonnet-4-6"));
    }

    #[test]
    fn resolver_does_not_bridge_dotted_and_hyphenated_models() {
        let models = vec!["claude-opus-4.8".to_string()];
        let result = resolve_model_with_catalog("claude-opus-4-8", &models);
        assert_eq!(result.source, ModelResolutionSource::PassThrough);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-opus-4-8"));
        let result = resolve_model_with_catalog("claude-opus-4.8", &models);
        assert_eq!(result.source, ModelResolutionSource::ExactUpstream);
        assert_eq!(
            resolve_model_with_catalog("opus", &models)
                .upstream_model
                .as_deref(),
            Some("opus")
        );
        let models = vec!["claude-opus-4-8".to_string()];
        let result = resolve_model_with_catalog("claude-opus-4.8", &models);
        assert_eq!(result.source, ModelResolutionSource::PassThrough);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-opus-4.8"));
    }

    #[test]
    fn resolver_maps_dated_major_to_nearest_current_same_family_model() {
        let models = vec![
            "claude-sonnet-4".to_string(),
            "claude-sonnet-4-5".to_string(),
        ];
        let result = resolve_model_with_catalog("claude-sonnet-4-20250514", &models);
        assert_eq!(result.source, ModelResolutionSource::FamilyNormalized);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-sonnet-4-5"));
    }

    #[test]
    fn resolver_respects_disabled_cross_version_fallback() {
        let models = vec!["claude-sonnet-4-5".to_string()];
        let mapping = ModelMappingConfig {
            allow_version_fallback: false,
            ..ModelMappingConfig::default()
        };
        let result = resolve_model_with_catalog_mapping_and_mode(
            "claude-sonnet-4-20250514",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );
        assert_eq!(result.source, ModelResolutionSource::PassThrough);
        assert_eq!(
            result.upstream_model.as_deref(),
            Some("claude-sonnet-4-20250514")
        );
    }

    #[test]
    fn explicit_mapping_wins_over_automatic_model_resolution() {
        let models = vec!["claude-sonnet-4-5".to_string()];
        let mapping = ModelMappingConfig {
            rules: vec![crate::model::config::ModelMappingRule {
                enabled: true,
                source: "claude-sonnet-4-20250514".to_string(),
                target: "custom-sonnet".to_string(),
                kind: ModelMappingRuleKind::Alias,
                note: None,
            }],
            ..ModelMappingConfig::default()
        };
        let result = resolve_model_with_catalog_mapping_and_mode(
            "claude-sonnet-4-20250514",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );
        assert_eq!(result.source, ModelResolutionSource::Alias);
        assert_eq!(result.upstream_model.as_deref(), Some("custom-sonnet"));
    }

    #[test]
    fn resolver_does_not_cross_families_by_default() {
        let models = vec!["claude-opus-4-7".to_string()];
        let result = resolve_model_with_catalog("claude-sonnet-4-20250514", &models);
        assert_eq!(result.source, ModelResolutionSource::PassThrough);
        assert_eq!(
            result.upstream_model.as_deref(),
            Some("claude-sonnet-4-20250514")
        );
    }

    #[test]
    fn resolver_can_cross_families_only_when_enabled() {
        let models = vec!["claude-opus-4-7".to_string()];
        let mapping = ModelMappingConfig {
            allow_cross_family_fallback: true,
            ..ModelMappingConfig::default()
        };
        let result = resolve_model_with_catalog_mapping_and_mode(
            "claude-sonnet-4-20250514",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );
        assert_eq!(result.source, ModelResolutionSource::FamilyNormalized);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-opus-4-7"));
    }

    #[test]
    fn resolver_matches_synced_fable_models_from_official_request_forms() {
        let models = vec!["claude-fable-5".to_string(), "claude-fable-5-1".to_string()];

        let exact = resolve_model_with_catalog("claude-fable-5", &models);
        assert_eq!(exact.source, ModelResolutionSource::ExactUpstream);
        assert_eq!(exact.upstream_model.as_deref(), Some("claude-fable-5"));

        for requested in ["claude-fable-5-thinking", "claude-fable-5[1m]-thinking"] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.source,
                if requested == "claude-fable-5-1" {
                    ModelResolutionSource::ExactUpstream
                } else {
                    ModelResolutionSource::Alias
                },
                "{requested}"
            );
            assert_eq!(
                result.upstream_model.as_deref(),
                Some("claude-fable-5"),
                "{requested}"
            );
        }

        for requested in [
            "claude-fable-5-1",
            "claude-fable-5-1-thinking",
            "claude-fable-5-1[1m]-thinking",
            "fable",
        ] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.source,
                if requested == "claude-fable-5-1" {
                    ModelResolutionSource::ExactUpstream
                } else {
                    ModelResolutionSource::Alias
                },
                "{requested}"
            );
            assert_eq!(
                result.upstream_model.as_deref(),
                Some("claude-fable-5-1"),
                "{requested}"
            );
        }

        assert_eq!(
            resolve_model_with_catalog("fable5", &models)
                .upstream_model
                .as_deref(),
            Some("fable5")
        );
    }

    #[test]
    fn resolver_matches_future_synced_minor_versions_without_hardcoded_branches() {
        let models = vec![
            "claude-opus-4-5".to_string(),
            "claude-opus-4-9".to_string(),
            "claude-sonnet-4-10".to_string(),
        ];

        let opus = resolve_model_with_catalog("claude-opus-4-9", &models);
        assert_eq!(opus.source, ModelResolutionSource::ExactUpstream);
        assert_eq!(opus.upstream_model.as_deref(), Some("claude-opus-4-9"));

        let sonnet = resolve_model_with_catalog("claude-sonnet-4-10", &models);
        assert_eq!(sonnet.source, ModelResolutionSource::ExactUpstream);
        assert_eq!(sonnet.upstream_model.as_deref(), Some("claude-sonnet-4-10"));
    }

    #[test]
    fn resolver_aliases_choose_highest_current_model_in_requested_family() {
        let models = vec![
            "claude-opus-4-7".to_string(),
            "claude-opus-4-8".to_string(),
            "claude-sonnet-4-6".to_string(),
            "claude-sonnet-5-5".to_string(),
            "claude-haiku-4-5".to_string(),
            "claude-haiku-5-5".to_string(),
            "claude-fable-5".to_string(),
            "claude-fable-5-1".to_string(),
        ];

        let opus = resolve_model_with_catalog("opus", &models);
        assert_eq!(opus.source, ModelResolutionSource::Alias);
        assert_eq!(opus.upstream_model.as_deref(), Some("claude-opus-4-8"));

        let default = resolve_model_with_catalog("default", &models);
        assert_eq!(default.source, ModelResolutionSource::Alias);
        assert_eq!(default.upstream_model.as_deref(), Some("claude-opus-4-8"));

        let sonnet = resolve_model_with_catalog("sonnet", &models);
        assert_eq!(sonnet.source, ModelResolutionSource::Alias);
        assert_eq!(sonnet.upstream_model.as_deref(), Some("claude-sonnet-5-5"));

        let haiku = resolve_model_with_catalog("haiku", &models);
        assert_eq!(haiku.source, ModelResolutionSource::Alias);
        assert_eq!(haiku.upstream_model.as_deref(), Some("claude-haiku-5-5"));

        let fable = resolve_model_with_catalog("fable", &models);
        assert_eq!(fable.source, ModelResolutionSource::Alias);
        assert_eq!(fable.upstream_model.as_deref(), Some("claude-fable-5-1"));

        let newer_only = resolve_model_with_catalog(
            "sonnet",
            &[
                "claude-sonnet-5".to_string(),
                "claude-sonnet-5-5".to_string(),
            ],
        );
        assert_eq!(newer_only.source, ModelResolutionSource::Alias);
        assert_eq!(
            newer_only.upstream_model.as_deref(),
            Some("claude-sonnet-5-5")
        );
    }

    #[test]
    fn resolver_explicit_versions_prefer_same_family_and_minor_before_newer_models() {
        let models = vec![
            "claude-haiku-4-5".to_string(),
            "claude-haiku-5-5".to_string(),
            "claude-sonnet-4-6".to_string(),
            "claude-sonnet-5-5".to_string(),
            "claude-opus-4-7".to_string(),
            "claude-opus-5-5".to_string(),
            "claude-fable-5".to_string(),
            "claude-fable-5-1".to_string(),
        ];

        for (requested, expected) in [
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
            ("claude-haiku-4-5-20251001-thinking", "claude-haiku-4-5"),
            ("claude-sonnet-4-6", "claude-sonnet-4-6"),
            ("claude-opus-4-7", "claude-opus-4-7"),
            ("claude-fable-5-1", "claude-fable-5-1"),
        ] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.upstream_model.as_deref(),
                Some(expected),
                "{requested} must not drift to a newer family model"
            );
        }
    }

    #[test]
    fn resolver_preserves_thinking_preference_for_version_equivalent_models() {
        let models = vec![
            "claude-opus-4-8".to_string(),
            "claude-opus-4-8-thinking".to_string(),
        ];

        let result = resolve_model_with_catalog("claude-opus-4-8-thinking[1m]", &models);

        assert_eq!(result.source, ModelResolutionSource::Alias);
        assert_eq!(
            result.upstream_model.as_deref(),
            Some("claude-opus-4-8-thinking")
        );
    }

    #[test]
    fn resolver_maps_known_unavailable_minor_versions_to_closest_family_model() {
        let models = vec!["claude-opus-4-5".to_string(), "claude-opus-4-6".to_string()];

        // claude-opus-4-8 is a known model (static list / seed) that this catalog lacks.
        let result = resolve_model_with_catalog("claude-opus-4-8", &models);

        assert_eq!(result.source, ModelResolutionSource::FamilyNormalized);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-opus-4-6"));
        assert!(result.note.unwrap().contains("closest same-family"));
    }

    #[test]
    fn resolver_uses_same_family_catalog_for_unlisted_minor_versions() {
        let models = vec![
            "claude-opus-4-5".to_string(),
            "claude-sonnet-4-6".to_string(),
        ];

        for (requested, expected) in [
            ("claude-sonnet-4-7", "claude-sonnet-4-6"),
            ("claude-sonnet-4-7-thinking", "claude-sonnet-4-6"),
            ("claude-opus-4-9", "claude-opus-4-5"),
        ] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.source,
                ModelResolutionSource::FamilyNormalized,
                "{requested}"
            );
            assert_eq!(result.upstream_model.as_deref(), Some(expected));
        }
        let haiku = resolve_model_with_catalog("claude-haiku-4-6", &models);
        assert_eq!(haiku.source, ModelResolutionSource::PassThrough);
        assert_eq!(haiku.upstream_model.as_deref(), Some("claude-haiku-4-6"));
        for requested in ["claude-foo-9-9", "gpt-4o"] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.source,
                ModelResolutionSource::PassThrough,
                "{requested}"
            );
        }
        let fable = resolve_model_with_catalog("claude-fable-5-1", &models);
        assert_eq!(fable.source, ModelResolutionSource::PassThrough);
        assert_eq!(fable.upstream_model.as_deref(), Some("claude-fable-5-1"));
    }

    #[test]
    fn thinking_suffixed_models_split_into_base_model_and_thinking_mode() {
        // A discovered catalog without `-thinking` variants: every `-thinking` request must
        // resolve to the matching base model while the requested name keeps the thinking flag.
        let models = [
            "claude-haiku-4-5",
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4",
            "claude-sonnet-4-5",
            "claude-sonnet-4-5-20250929",
            "claude-sonnet-4-6",
            "claude-sonnet-4-6",
            "claude-sonnet-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-fable-5",
            "claude-fable-5-1",
            "claude-opus-4-5",
            "claude-opus-4-5-20251101",
            "claude-opus-4-6",
            "claude-opus-4-6",
            "claude-opus-4-7",
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-opus-5-5",
        ]
        .map(str::to_string)
        .to_vec();
        for (requested, expected_upstream) in [
            ("sonnet-thinking", "claude-sonnet-5-5"),
            ("opus-thinking", "claude-opus-5-5"),
            ("haiku-thinking", "claude-haiku-5-5"),
            ("claude-sonnet-4-5-thinking", "claude-sonnet-4-5"),
            ("claude-opus-4-5-thinking", "claude-opus-4-5"),
            ("claude-haiku-4-5-thinking", "claude-haiku-4-5"),
            ("claude-sonnet-4-6-thinking", "claude-sonnet-4-6"),
            ("claude-opus-4-6-thinking", "claude-opus-4-6"),
            ("claude-opus-4-7-thinking", "claude-opus-4-7"),
            ("claude-opus-4-8-thinking", "claude-opus-4-8"),
            ("claude-sonnet-5-thinking", "claude-sonnet-5"),
            ("claude-sonnet-5-5-thinking", "claude-sonnet-5-5"),
            ("claude-haiku-5-5-thinking", "claude-haiku-5-5"),
            ("claude-fable-5-thinking", "claude-fable-5"),
            ("claude-fable-5-1-thinking", "claude-fable-5-1"),
            ("claude-fable-5-1[1m]-thinking", "claude-fable-5-1"),
            ("claude-opus-5-thinking", "claude-opus-5"),
            ("claude-opus-5-5-thinking", "claude-opus-5-5"),
            ("claude-opus-5-5-thinking", "claude-opus-5-5"),
            (
                "claude-sonnet-4-5-20250929-thinking",
                "claude-sonnet-4-5-20250929",
            ),
            (
                "claude-opus-4-5-20251101-thinking",
                "claude-opus-4-5-20251101",
            ),
            (
                "claude-haiku-4-5-20251001-thinking",
                "claude-haiku-4-5-20251001",
            ),
            ("claude-sonnet-4-20250514-thinking", "claude-sonnet-4-5"),
            ("sonnet[1m]-thinking", "claude-sonnet-5-5"),
            ("opus-thinking[1m]", "claude-opus-5-5"),
            ("claude-sonnet-4-6-thinking[1m]", "claude-sonnet-4-6"),
            ("claude-sonnet-4-6[1m]-thinking", "claude-sonnet-4-6"),
            ("claude-opus-4-8-thinking[1m]", "claude-opus-4-8"),
            ("claude-opus-4-8[1m]-thinking", "claude-opus-4-8"),
            (
                "claude-sonnet-4-5-20250929[1m]-thinking",
                "claude-sonnet-4-5-20250929",
            ),
        ] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.upstream_model.as_deref(),
                Some(expected_upstream),
                "{requested}"
            );
            assert!(
                strip_model_compat_suffixes(requested).1,
                "{requested} must keep the thinking mode"
            );
            // Same-spelling and suffix-only requests still need to match a credential listing
            // the resolved base model. Cross-version requests are matched by the resolved
            // catalog id at the scheduler boundary, so the raw dated id is intentionally not
            // used as a credential capability probe here.
            let (requested_base, _) = strip_model_compat_suffixes(requested);
            if requested.starts_with("claude-") && expected_upstream == requested_base {
                assert!(
                    crate::model::model_support::model_is_supported_by_list(
                        &[expected_upstream.to_string()],
                        &[Some(requested)],
                    ),
                    "{requested} must schedule on credentials listing {expected_upstream}"
                );
            }
        }
    }

    #[test]
    fn resolver_uses_catalog_for_any_structurally_valid_claude_version() {
        let models = vec!["claude-sonnet-4-5".to_string()];
        for requested in [
            "claude-sonnet-4-7",
            "claude-sonnet-4-20250514",
            "claude-sonnet-99-1",
        ] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.upstream_model.as_deref(),
                Some("claude-sonnet-4-5"),
                "{requested} must use the current same-family catalog"
            );
            assert_eq!(result.source, ModelResolutionSource::FamilyNormalized);
        }
        assert_eq!(
            resolve_model_with_catalog("claude-foo-9-9", &models)
                .upstream_model
                .as_deref(),
            Some("claude-foo-9-9")
        );
    }

    #[test]
    fn resolver_maps_known_sonnet_46_to_closest_free_pool_model() {
        let models = vec![
            "auto".to_string(),
            "claude-haiku-4-5".to_string(),
            "claude-sonnet-4".to_string(),
            "claude-sonnet-4-5".to_string(),
            "deepseek-3.2".to_string(),
            "glm-5".to_string(),
        ];

        for requested in [
            "claude-sonnet-4-6",
            "claude-sonnet-4-6",
            "claude-sonnet-4-6-thinking",
        ] {
            let result = resolve_model_with_catalog(requested, &models);
            assert_eq!(
                result.source,
                ModelResolutionSource::FamilyNormalized,
                "{requested}"
            );
            assert_eq!(result.requested_model, requested);
            assert_eq!(result.upstream_model.as_deref(), Some("claude-sonnet-4-5"));
        }
    }

    #[test]
    fn resolver_matches_standard_minor_ids_exactly() {
        let models = vec!["claude-sonnet-4-6".to_string()];

        let dashed = resolve_model_with_catalog("claude-sonnet-4-6", &models);
        assert_eq!(dashed.source, ModelResolutionSource::ExactUpstream);
        assert_eq!(dashed.upstream_model.as_deref(), Some("claude-sonnet-4-6"));

        let thinking_models = vec!["claude-sonnet-4-6-thinking".to_string()];
        let thinking = resolve_model_with_catalog("claude-sonnet-4-6-thinking", &thinking_models);
        assert_eq!(thinking.source, ModelResolutionSource::ExactUpstream);
        assert_eq!(
            thinking.upstream_model.as_deref(),
            Some("claude-sonnet-4-6-thinking")
        );
    }

    #[test]
    fn exact_only_still_requires_literal_upstream_model_ids() {
        let models = vec!["claude-opus-4.8".to_string()];

        let result = resolve_model_with_catalog_and_mode(
            "claude-opus-4-8",
            &models,
            ModelResolutionMode::ExactOnly,
        );

        assert_eq!(result.source, ModelResolutionSource::Unsupported);
        assert!(result.upstream_model.is_none());
    }

    #[test]
    fn disabled_mapping_passes_unmatched_models_through_without_auto_rules() {
        let models = vec!["claude-opus-4.8".to_string()];
        let mapping = ModelMappingConfig {
            enabled: false,
            auto_generate_rules: false,
            allow_version_fallback: true,
            allow_cross_family_fallback: false,
            rules: vec![],
        };

        let result = resolve_model_with_catalog_mapping_and_mode(
            "claude-opus-4-8",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );

        assert_eq!(result.source, ModelResolutionSource::PassThrough);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-opus-4-8"));
    }

    #[test]
    fn enabled_mapping_without_rules_or_auto_generation_only_keeps_exact_matches() {
        let models = vec!["claude-opus-4.8".to_string()];
        let mapping = ModelMappingConfig {
            enabled: true,
            auto_generate_rules: false,
            allow_version_fallback: true,
            allow_cross_family_fallback: false,
            rules: vec![],
        };

        let exact = resolve_model_with_catalog_mapping_and_mode(
            "claude-opus-4.8",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );
        assert_eq!(exact.source, ModelResolutionSource::ExactUpstream);
        assert_eq!(exact.upstream_model.as_deref(), Some("claude-opus-4.8"));

        let dashed = resolve_model_with_catalog_mapping_and_mode(
            "claude-opus-4-8",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );
        assert_eq!(dashed.source, ModelResolutionSource::PassThrough);
        assert_eq!(dashed.upstream_model.as_deref(), Some("claude-opus-4-8"));

        let suffixed = resolve_model_with_catalog_mapping_and_mode(
            "claude-opus-4-8[1m]",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );
        assert_eq!(suffixed.source, ModelResolutionSource::PassThrough);
        assert_eq!(
            suffixed.upstream_model.as_deref(),
            Some("claude-opus-4-8[1m]")
        );
    }

    #[test]
    fn configured_mapping_rule_overrides_auto_fallback_rules() {
        let models = vec!["claude-opus-4-8".to_string()];
        let mapping = ModelMappingConfig {
            enabled: true,
            auto_generate_rules: false,
            allow_version_fallback: true,
            allow_cross_family_fallback: false,
            rules: vec![crate::model::config::ModelMappingRule {
                enabled: true,
                source: "opus".to_string(),
                target: "claude-opus-4-8".to_string(),
                kind: ModelMappingRuleKind::Fallback,
                note: None,
            }],
        };

        let result = resolve_model_with_catalog_mapping_and_mode(
            "opus",
            &models,
            ModelResolutionMode::Compatible,
            &mapping,
        );

        assert_eq!(result.source, ModelResolutionSource::FamilyNormalized);
        assert_eq!(result.upstream_model.as_deref(), Some("claude-opus-4-8"));
    }

    #[test]
    fn resolver_can_follow_future_family_models_after_upstream_sync() {
        let models = vec![
            "claude-sonnet-4-9-20270101".to_string(),
            "claude-opus-5-20270101".to_string(),
        ];

        let sonnet = resolve_model_with_catalog("sonnet", &models);
        assert_eq!(sonnet.source, ModelResolutionSource::Alias);
        assert_eq!(
            sonnet.upstream_model.as_deref(),
            Some("claude-sonnet-4-9-20270101")
        );

        let default = resolve_model_with_catalog("default", &models);
        assert_eq!(default.source, ModelResolutionSource::Alias);
        assert_eq!(
            default.upstream_model.as_deref(),
            Some("claude-opus-5-20270101")
        );
    }

    #[test]
    fn resolver_keeps_common_aliases_usable_when_upstream_aliases_are_absent() {
        let models = vec![
            "claude-opus-4-7".to_string(),
            "claude-sonnet-4-6".to_string(),
            "claude-haiku-4-5".to_string(),
        ];

        let best = resolve_model_with_catalog("best", &models);
        assert_eq!(best.source, ModelResolutionSource::Alias);
        assert_eq!(best.upstream_model.as_deref(), Some("claude-opus-4-7"));

        let default = resolve_model_with_catalog("default", &models);
        assert_eq!(default.source, ModelResolutionSource::Alias);
        assert_eq!(default.upstream_model.as_deref(), Some("claude-opus-4-7"));

        let sonnet = resolve_model_with_catalog("sonnet", &models);
        assert_eq!(sonnet.source, ModelResolutionSource::Alias);
        assert_eq!(sonnet.upstream_model.as_deref(), Some("claude-sonnet-4-6"));

        let haiku = resolve_model_with_catalog("haiku", &models);
        assert_eq!(haiku.source, ModelResolutionSource::Alias);
        assert_eq!(haiku.upstream_model.as_deref(), Some("claude-haiku-4-5"));
    }

    #[test]
    fn resolver_maps_sonnet_alias_to_synced_45_when_alias_absent() {
        let models = vec![
            "auto".to_string(),
            "claude-haiku-4-5".to_string(),
            "claude-sonnet-4".to_string(),
            "claude-sonnet-4-5".to_string(),
            "deepseek-3.2".to_string(),
            "glm-5".to_string(),
            "minimax-m2.1".to_string(),
            "minimax-m2.5".to_string(),
            "qwen3-coder-next".to_string(),
        ];

        let sonnet = resolve_model_with_catalog("sonnet", &models);

        assert_eq!(sonnet.source, ModelResolutionSource::Alias);
        assert_eq!(sonnet.upstream_model.as_deref(), Some("claude-sonnet-4-5"));
    }

    #[test]
    fn model_resolution_modes_keep_compatible_default_behavior() {
        let models = vec!["claude-sonnet-4-6".to_string()];

        let compatible =
            resolve_model_with_catalog_and_mode("sonnet", &models, ModelResolutionMode::Compatible);
        assert_eq!(compatible.source, ModelResolutionSource::Alias);
        assert_eq!(
            compatible.upstream_model.as_deref(),
            Some("claude-sonnet-4-6")
        );

        let alias_only =
            resolve_model_with_catalog_and_mode("sonnet", &models, ModelResolutionMode::AliasOnly);
        assert_eq!(alias_only.source, ModelResolutionSource::Alias);
        assert_eq!(
            alias_only.upstream_model.as_deref(),
            Some("claude-sonnet-4-6")
        );

        let exact_only =
            resolve_model_with_catalog_and_mode("sonnet", &models, ModelResolutionMode::ExactOnly);
        assert_eq!(exact_only.source, ModelResolutionSource::Unsupported);
        assert!(exact_only.upstream_model.is_none());
    }

    #[test]
    fn alias_only_rejects_family_normalized_future_model_names() {
        let models = vec!["claude-sonnet-4-6".to_string()];

        let compatible = resolve_model_with_catalog_and_mode(
            "claude-sonnet-5-20270101",
            &models,
            ModelResolutionMode::Compatible,
        );
        assert_eq!(compatible.source, ModelResolutionSource::FamilyNormalized);
        assert_eq!(
            compatible.upstream_model.as_deref(),
            Some("claude-sonnet-4-6")
        );

        let alias_only = resolve_model_with_catalog_and_mode(
            "claude-sonnet-5-20270101",
            &models,
            ModelResolutionMode::AliasOnly,
        );
        assert_eq!(alias_only.source, ModelResolutionSource::PassThrough);
        assert_eq!(
            alias_only.upstream_model.as_deref(),
            Some("claude-sonnet-5-20270101")
        );
    }

    #[test]
    fn standard_models_list_only_hyphenated_claude_ids() {
        let ids: Vec<String> = ModelCapabilitiesCatalog::default()
            .standard_anthropic_models()
            .into_iter()
            .map(|model| model.id)
            .collect();

        assert!(ids.iter().any(|id| id == "claude-opus-4-6"));
        assert!(ids.iter().any(|id| id == "claude-sonnet-4-5"));
        for id in &ids {
            assert!(
                !(id.starts_with("claude-") && id.contains('.')),
                "上游 dotted id listed: {id}"
            );
            assert!(
                id == "sonnet-thinking" || !id.ends_with("-thinking"),
                "unexpected thinking variant listed: {id}"
            );
            assert!(!id.contains("[1m]"), "1m variant listed: {id}");
            assert!(
                !MODEL_LISTING_ALIASES.contains(&id.as_str()),
                "alias listed: {id}"
            );
        }
        let mut deduped = ids.clone();
        deduped.dedup();
        assert_eq!(ids, deduped);
    }

    #[test]
    fn unlisted_catalog_entries_are_not_resynthesized_by_compatibility_models() {
        let catalog = ModelCapabilitiesCatalog::new();
        let mut status = ModelCapabilitiesCatalog::seed_status();
        for item in &mut status.models {
            if item.model.contains("sonnet") {
                item.listed = false;
            }
        }
        catalog.load_persisted_status(status);
        let models = catalog.standard_anthropic_models();
        assert!(!models.is_empty());
        assert!(models.iter().all(|model| !model.id.contains("sonnet")));
        for id in [
            "claude-sonnet-4-5",
            "claude-sonnet-4-5-thinking",
            "sonnet-thinking",
        ] {
            assert!(catalog.standard_anthropic_model(id).is_none(), "{id}");
        }
    }

    #[test]
    fn standard_model_lookup_accepts_request_spellings() {
        let catalog = ModelCapabilitiesCatalog::default();
        let lookup = |id: &str| catalog.standard_anthropic_model(id).map(|model| model.id);

        assert_eq!(
            lookup("claude-opus-4-6").as_deref(),
            Some("claude-opus-4-6")
        );
        assert!(lookup("claude-opus-4.6").is_none());
        assert_eq!(
            lookup("claude-opus-4-6-thinking").as_deref(),
            Some("claude-opus-4-6")
        );
        assert_eq!(
            lookup("claude-opus-4-6[1m]").as_deref(),
            Some("claude-opus-4-6")
        );
        assert!(lookup("sonnet").is_some_and(|id| id.starts_with("claude-sonnet-")));
        assert_eq!(lookup("claude-nonexistent-9-9"), None);
    }
}
