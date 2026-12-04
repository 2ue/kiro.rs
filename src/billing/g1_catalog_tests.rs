use super::*;

fn price(input: f64) -> ModelPricing {
    ModelPricing {
        input_cost_per_token: input,
        output_cost_per_token: 1.0,
        ..ModelPricing::default()
    }
}

#[test]
fn same_model_prices_and_deletion_are_partitioned_by_platform() {
    let catalog = PricingCatalog::new();
    catalog
        .upsert_manual_price_for_platform(Platform::Claude, "same-model", price(1.0))
        .unwrap();
    catalog
        .upsert_manual_price_for_platform(Platform::Gemini, " models/SAME-MODEL ", price(9.0))
        .unwrap();
    assert_eq!(
        catalog
            .model_pricing("same-model")
            .unwrap()
            .input_cost_per_token,
        1.0
    );
    assert_eq!(
        catalog
            .model_pricing_for_platform(Platform::Gemini, "same-model")
            .unwrap()
            .input_cost_per_token,
        9.0
    );
    catalog.delete_manual_price_for_platform(Platform::Gemini, "models/same-model");
    assert!(
        catalog
            .model_pricing_for_platform(Platform::Gemini, "same-model")
            .is_none()
    );
    assert_eq!(
        catalog
            .model_pricing("same-model")
            .unwrap()
            .input_cost_per_token,
        1.0
    );
}

#[test]
fn unregistered_platform_has_no_claude_fallback_and_empty_reload_clears_only_its_state() {
    let catalog = PricingCatalog::new();
    assert!(!catalog.status_for_platform(Platform::Gemini).available);
    assert!(
        catalog
            .model_pricing_for_platform(Platform::Gemini, "claude-sonnet-4")
            .is_none()
    );
    catalog
        .upsert_manual_price_for_platform(Platform::Gemini, "x", price(1.0))
        .unwrap();
    let mut status = catalog.status_for_platform(Platform::Gemini);
    assert!(
        status
            .models
            .iter()
            .all(|item| item.platform == Platform::Gemini)
    );
    status.models.clear();
    catalog.load_persisted_status_for_platform(Platform::Gemini, status);
    assert!(!catalog.status_for_platform(Platform::Gemini).available);
    assert!(catalog.status().available);
}
