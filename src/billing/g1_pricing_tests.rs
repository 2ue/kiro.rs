use super::*;

fn usage(input: i32, read: i32) -> CacheUsage {
    CacheUsage {
        input_tokens: input,
        cache_read_input_tokens: read,
        output_tokens: 10,
        total_input_tokens: input.saturating_add(read),
        cache_creation_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

fn tiered() -> ModelPricing {
    ModelPricing {
        input_cost_per_token: 1.0,
        output_cost_per_token: 2.0,
        cache_read_input_token_cost: 0.25,
        tier_threshold_tokens: Some(200_000),
        input_cost_per_token_above_threshold: Some(3.0),
        output_cost_per_token_above_threshold: Some(4.0),
        cache_read_input_token_cost_above_threshold: Some(0.5),
        ..ModelPricing::default()
    }
}

#[test]
fn tier_uses_input_plus_read_and_strict_threshold_for_entire_request() {
    let pricing = tiered();
    for (input, read) in [(199_999, 0), (100_000, 100_000)] {
        assert_eq!(
            pricing.estimate(usage(input, read)),
            f64::from(input) + 20.0 + f64::from(read) * 0.25
        );
    }
    let tokens = usage(100_001, 100_000);
    assert_eq!(pricing.estimate(tokens), 300_003.0 + 40.0 + 50_000.0);
    assert_eq!(
        pricing.effective_for_usage(tokens).tier_threshold_tokens,
        None
    );
}

#[test]
fn missing_high_rate_falls_back_per_item_and_no_tier_keeps_base() {
    let mut pricing = tiered();
    pricing.output_cost_per_token_above_threshold = None;
    assert_eq!(pricing.estimate(usage(200_001, 0)), 600_003.0 + 20.0);
    pricing.tier_threshold_tokens = None;
    assert_eq!(pricing.estimate(usage(200_001, 0)), 200_001.0 + 20.0);
}

#[test]
fn threshold_comparison_does_not_overflow_or_count_negative_input() {
    let pricing = tiered();
    assert_eq!(
        pricing
            .effective_for_usage(usage(i32::MAX, i32::MAX))
            .input_cost_per_token,
        3.0
    );
    assert_eq!(
        pricing
            .effective_for_usage(usage(-1, 200_000))
            .input_cost_per_token,
        1.0
    );
}

#[test]
fn gemini_write_prices_stay_zero_without_changing_claude_ttl_derivation() {
    let pricing = ModelPricing {
        input_cost_per_token: 2.0,
        output_cost_per_token: 1.0,
        cache_creation_input_token_cost: 3.0,
        ..ModelPricing::default()
    };
    let gemini = pricing.for_platform(Platform::Gemini);
    assert_eq!(gemini.cache_creation_input_token_cost, 0.0);
    assert_eq!(gemini.cache_creation_1h_input_token_cost, 0.0);
    assert_eq!(
        pricing
            .for_platform(Platform::Claude)
            .cache_creation_1h_input_token_cost,
        4.0
    );
    let mut tokens = usage(1, 0);
    tokens.cache_creation_input_tokens = 100;
    tokens.cache_creation_1h_input_tokens = 100;
    assert_eq!(gemini.estimate_for_platform(Platform::Gemini, tokens), 12.0);
}

#[test]
fn invalid_prices_and_incomplete_tier_configuration_are_rejected() {
    let mut price = tiered();
    assert!(price.validate().is_ok());
    price.tier_threshold_tokens = None;
    assert!(price.validate().is_err());
    price.tier_threshold_tokens = Some(0);
    assert!(price.validate().is_err());
    price.tier_threshold_tokens = Some(1);
    price.input_cost_per_token_above_threshold = Some(f64::NAN);
    assert!(price.validate().is_err());
    price.input_cost_per_token_above_threshold = Some(-1.0);
    assert!(price.validate().is_err());
}
