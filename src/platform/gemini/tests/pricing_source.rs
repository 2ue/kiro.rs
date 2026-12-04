use super::*;
use serde_json::json;

#[test]
fn gemini_price_source_filters_provider_and_preserves_exact_model_and_tier_fields() {
    let source = GeminiPricingSource;
    let value = json!({
        "gemini/test-model":{"litellm_provider":"gemini","mode":"chat","input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000001,"input_cost_per_token_above_200k_tokens":0.000003,"cache_creation_input_token_cost":0.123},
        "claude-test":{"litellm_provider":"anthropic","mode":"chat","input_cost_per_token":9.0,"output_cost_per_token":9.0},
        "embed-model":{"litellm_provider":"gemini","mode":"embedding","input_cost_per_token":9.0,"output_cost_per_token":9.0}
    });
    let candidates = BTreeSet::from(["test-model".into()]);
    let prices = source.parse_prices(&value, &candidates).unwrap();
    assert_eq!(prices.len(), 1);
    let price = prices["test-model"];
    assert_eq!(price.cache_creation_input_token_cost, 0.0);
    assert_eq!(price.cache_creation_1h_input_token_cost, 0.0);
    assert_eq!(price.tier_threshold_tokens, Some(200_000));
    assert_eq!(price.input_cost_per_token_above_threshold, Some(0.000003));
    assert_eq!(price.output_cost_per_token_above_threshold, None);
    assert_eq!(source.parse_model_candidates(&value).len(), 1);
    assert_eq!(
        source.canonical_model(" models/Gemini-2.5-pro-thinking "),
        "gemini-2.5-pro-thinking"
    );
}

#[test]
fn gemini_price_source_rejects_bad_base_prices_without_deriving_cache_write_rates() {
    let source = GeminiPricingSource;
    let value = json!({"model":{"litellm_provider":"gemini","mode":"chat","input_cost_per_token":-1.0,"output_cost_per_token":0.1}});
    assert!(
        source
            .parse_prices(&value, &BTreeSet::from(["model".into()]))
            .is_err()
    );
    assert!(source.parse_prices(&json!([]), &BTreeSet::new()).is_err());
}

#[test]
fn gemini_remote_key_precedence_is_order_independent_and_shared_by_prices_and_catalog() {
    let source = GeminiPricingSource;
    let raw = r#"{"model":{"litellm_provider":"gemini","mode":"chat","input_cost_per_token":1.0,"output_cost_per_token":2.0,"max_input_tokens":100},"gemini/model":{"litellm_provider":"gemini","mode":"chat","input_cost_per_token":3.0,"output_cost_per_token":4.0,"max_input_tokens":200},"models/model":{"litellm_provider":"gemini","mode":"chat","input_cost_per_token":5.0,"output_cost_per_token":6.0,"max_input_tokens":300}}"#;
    let first: Value = serde_json::from_str(raw).unwrap();
    let mut second = serde_json::Map::new();
    for (key, value) in first.as_object().unwrap().iter().rev() {
        second.insert(key.clone(), value.clone());
    }
    let candidates = BTreeSet::from(["model".into()]);
    for value in [first, Value::Object(second)] {
        let prices = source.parse_prices(&value, &candidates).unwrap();
        assert_eq!(prices["model"].input_cost_per_token, 1.0);
        let models = source.parse_model_candidates(&value);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].model, "model");
        assert_eq!(models[0].max_input_tokens, Some(100));
        assert!(models[0].has_pricing);
    }
}

#[test]
fn gemini_remote_key_invalid_preferred_entry_is_not_silently_priced_by_alias() {
    let source = GeminiPricingSource;
    let value = json!({
        "model":{"litellm_provider":"gemini","mode":"chat","input_cost_per_token":-1.0,"output_cost_per_token":2.0,"max_input_tokens":100},
        "gemini/model":{"litellm_provider":"gemini","mode":"chat","input_cost_per_token":3.0,"output_cost_per_token":4.0,"max_input_tokens":200}
    });
    assert!(
        source
            .parse_prices(&value, &BTreeSet::from(["model".into()]))
            .is_err()
    );
    let models = source.parse_model_candidates(&value);
    assert_eq!(models[0].max_input_tokens, Some(100));
    assert!(!models[0].has_pricing);
}
