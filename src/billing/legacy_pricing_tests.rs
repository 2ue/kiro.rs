pub use crate::billing::catalog::{ModelPriceItem, PricingCatalog, PricingStatus};
pub use crate::billing::pricing::ModelPricing;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::contracts::usage::CacheUsage;
    use crate::platform::claude::pricing_source::{
        DEFAULT_PRICING_SOURCE_URL, LITELLM_SOURCE, canonical_pricing_model, fallback_prices,
        litellm_candidate_keys, parse_litellm_prices, pricing_sync_candidates,
    };

    #[test]
    fn canonical_pricing_model_maps_aliases_and_thinking_suffixes() {
        assert_eq!(canonical_pricing_model("opus"), "opus");
        assert_eq!(
            canonical_pricing_model("claude-opus-4-5-20251101-thinking"),
            "claude-opus-4-5"
        );
        assert_eq!(
            canonical_pricing_model("claude-sonnet-4-6[1m]"),
            "claude-sonnet-4-6"
        );
        assert_eq!(
            canonical_pricing_model("claude-sonnet-4-6-thinking[1m]"),
            "claude-sonnet-4-6"
        );
    }

    #[test]
    fn fallback_pricing_estimates_cache_tokens() {
        let catalog = PricingCatalog::new();
        let usage = CacheUsage {
            total_input_tokens: 100_000,
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 3_000,
            cache_read_input_tokens: 96_990,
            cache_creation_5m_input_tokens: 3_000,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-sonnet-4-6", usage);

        assert!(estimate.available);
        assert!(estimate.cost_usd > 0.0);
        assert_eq!(estimate.model, "claude-sonnet-4-6");
    }

    #[test]
    fn persisted_remote_pricing_keeps_builtin_estimate_fallback() {
        let catalog = PricingCatalog::new();
        catalog.load_persisted_status(PricingStatus {
            available: true,
            source: LITELLM_SOURCE.to_string(),
            source_url: DEFAULT_PRICING_SOURCE_URL.to_string(),
            model_count: 1,
            last_synced_at: Some("2026-06-09T00:00:00Z".to_string()),
            last_error: None,
            models: vec![ModelPriceItem {
                platform: crate::common::contracts::platform::Platform::Claude,
                model: "claude-sonnet-4-5".to_string(),
                pricing: ModelPricing {
                    tier_threshold_tokens: None,
                    input_cost_per_token_above_threshold: None,
                    output_cost_per_token_above_threshold: None,
                    cache_read_input_token_cost_above_threshold: None,
                    input_cost_per_token: 0.000003,
                    output_cost_per_token: 0.000015,
                    cache_creation_input_token_cost: 0.00000375,
                    cache_creation_1h_input_token_cost: 0.0,
                    cache_read_input_token_cost: 0.0000003,
                },
                source: Some(LITELLM_SOURCE.to_string()),
            }],
        });
        let usage = CacheUsage {
            total_input_tokens: 100_000,
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 3_000,
            cache_read_input_tokens: 96_990,
            cache_creation_5m_input_tokens: 3_000,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-sonnet-4-6", usage);

        assert!(estimate.available);
        assert!(estimate.cost_usd > 0.0);
        assert_eq!(estimate.model, "claude-sonnet-4-6");
    }

    #[test]
    fn manual_pricing_estimates_exact_model_before_canonical_alias() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-5-20270101",
            ModelPricing {
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
                input_cost_per_token: 0.00001,
                output_cost_per_token: 0.00002,
                cache_creation_input_token_cost: 0.0000125,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.000001,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 50,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-5-20270101", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-5-20270101");
        assert!((estimate.cost_usd - 0.002).abs() < f64::EPSILON);
    }

    #[test]
    fn estimate_falls_back_to_same_family_version_price() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-4-8",
            ModelPricing {
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
                input_cost_per_token: 0.000005,
                output_cost_per_token: 0.000025,
                cache_creation_input_token_cost: 0.00000625,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.0000005,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 100,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-4-8-20260529-thinking", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-4-8");
        assert!((estimate.cost_usd - 0.003).abs() < f64::EPSILON);
    }

    #[test]
    fn estimate_matches_dashed_request_to_dotted_price_model() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-4.8",
            ModelPricing {
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
                input_cost_per_token: 0.000007,
                output_cost_per_token: 0.000031,
                cache_creation_input_token_cost: 0.000008,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.0000007,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-4-8", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-4.8");
        assert!((estimate.cost_usd - 0.00101).abs() < f64::EPSILON);
    }

    #[test]
    fn estimate_matches_dotted_request_to_dashed_price_model() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-4-8",
            ModelPricing {
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
                input_cost_per_token: 0.000007,
                output_cost_per_token: 0.000031,
                cache_creation_input_token_cost: 0.000008,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.0000007,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-4.8", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-4-8");
        assert!((estimate.cost_usd - 0.00101).abs() < f64::EPSILON);
    }

    #[test]
    fn litellm_candidate_keys_cover_anthropic_prefixed_models() {
        let sonnet = litellm_candidate_keys("claude-sonnet-4-6");
        assert!(sonnet.contains(&"anthropic.claude-sonnet-4-6".to_string()));

        let opus = litellm_candidate_keys("claude-opus-4-6");
        assert!(opus.contains(&"anthropic.claude-opus-4-6-v1".to_string()));

        let haiku = litellm_candidate_keys("claude-haiku-4-5");
        assert!(haiku.contains(&"anthropic.claude-haiku-4-5-20251001-v1:0".to_string()));
    }

    #[test]
    fn pricing_sync_candidates_include_capability_models_and_family_version_fallbacks() {
        let candidates = pricing_sync_candidates([
            "claude-opus-4-8-thinking".to_string(),
            "claude-opus-4.8".to_string(),
            "claude-opus-4-8-20260529".to_string(),
        ]);

        assert!(candidates.contains("claude-opus-4-8-thinking"));
        assert!(candidates.contains("claude-opus-4-8"));
        assert!(candidates.contains("claude-opus-4-8-20260529"));
    }

    #[test]
    fn parse_litellm_prices_uses_capability_models_without_static_whitelist() {
        let value = serde_json::json!({
            "claude-opus-4-8": {
                "input_cost_per_token": 0.000005,
                "output_cost_per_token": 0.000025,
                "cache_creation_input_token_cost": 0.00000625,
                "cache_read_input_token_cost": 0.0000005
            }
        });
        let candidates = pricing_sync_candidates(["claude-opus-4-8-thinking".to_string()]);

        let prices = parse_litellm_prices(&value, &candidates).unwrap();

        assert_eq!(
            prices.get("claude-opus-4-8").copied(),
            Some(ModelPricing {
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
                input_cost_per_token: 0.000005,
                output_cost_per_token: 0.000025,
                cache_creation_input_token_cost: 0.00000625,
                // The source has no 1-hour rate, so it is derived as 2x input.
                cache_creation_1h_input_token_cost: 0.00001,
                cache_read_input_token_cost: 0.0000005,
            })
        );
        assert!(!prices.contains_key("claude-opus-4-7"));
    }

    #[test]
    fn litellm_one_hour_cache_write_rate_is_read_and_billed() {
        let value = serde_json::json!({
            "claude-opus-5-5": {
                "input_cost_per_token": 0.000004,
                "output_cost_per_token": 0.00002,
                "cache_creation_input_token_cost": 0.000005,
                "cache_creation_input_token_cost_above_1hr": 0.000008,
                "cache_read_input_token_cost": 0.0000002
            }
        });
        let candidates = pricing_sync_candidates(["claude-opus-5-5".to_string()]);
        let pricing = parse_litellm_prices(&value, &candidates).unwrap()["claude-opus-5-5"];
        assert_eq!(pricing.cache_creation_1h_input_token_cost, 0.000008);

        let write = |five_minutes: i32, one_hour: i32| CacheUsage {
            total_input_tokens: five_minutes + one_hour,
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: five_minutes + one_hour,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: five_minutes,
            cache_creation_1h_input_tokens: one_hour,
        };
        let five_minute_cost = pricing.estimate(write(1_000_000, 0));
        let one_hour_cost = pricing.estimate(write(0, 1_000_000));
        assert!((five_minute_cost - 5.0).abs() < 1e-9, "{five_minute_cost}");
        assert!((one_hour_cost - 8.0).abs() < 1e-9, "{one_hour_cost}");
        // Mixed writes bill each part at its own rate.
        assert!((pricing.estimate(write(500_000, 500_000)) - 6.5).abs() < 1e-9);
    }

    #[test]
    fn missing_one_hour_rate_bills_two_times_input() {
        let pricing = ModelPricing {
            tier_threshold_tokens: None,
            input_cost_per_token_above_threshold: None,
            output_cost_per_token_above_threshold: None,
            cache_read_input_token_cost_above_threshold: None,
            input_cost_per_token: 0.000003,
            output_cost_per_token: 0.000015,
            cache_creation_input_token_cost: 0.00000375,
            cache_creation_1h_input_token_cost: 0.0,
            cache_read_input_token_cost: 0.0000003,
        };
        assert_eq!(
            pricing.effective_cache_creation_1h_input_token_cost(),
            0.000006
        );
        let usage = CacheUsage {
            total_input_tokens: 1_000_000,
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 1_000_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 1_000_000,
        };
        assert!((pricing.estimate(usage) - 6.0).abs() < 1e-9);
        // Built-in prices carry the 1-hour rate explicitly.
        let builtin = fallback_prices()["claude-sonnet-4-5"];
        assert_eq!(builtin.cache_creation_1h_input_token_cost, 0.000006);
    }
}
