use super::*;

fn price(platform: Option<&str>) -> serde_json::Value {
    let mut row = serde_json::json!({
        "model":"same-model", "input_cost_per_token":0.000001,
        "output_cost_per_token":0.000002, "cache_creation_input_token_cost":0,
        "cache_creation_1h_input_token_cost":0, "cache_read_input_token_cost":0
    });
    if let Some(platform) = platform {
        row["platform"] = serde_json::json!(platform);
    }
    row
}

#[test]
fn configuration_catalog_validation_uses_platform_model_key() {
    validate_configuration_catalog_rows(&[price(Some("claude")), price(Some("gemini"))], &[])
        .unwrap();
    assert!(
        validate_configuration_catalog_rows(&[price(None), price(Some("claude"))], &[]).is_err()
    );
    assert!(validate_configuration_catalog_rows(&[price(Some("unknown"))], &[]).is_err());
    assert!(
        validate_configuration_catalog_rows(
            &[],
            &[
                serde_json::json!({"platform":"claude","model":"same"}),
                serde_json::json!({"platform":"gemini","model":"same"})
            ]
        )
        .is_ok()
    );
    assert!(
        validate_configuration_catalog_rows(
            &[],
            &[
                serde_json::json!({"platform":"gemini","model":"same"}),
                serde_json::json!({"platform":"gemini","model":"same"})
            ]
        )
        .is_err()
    );
}

#[test]
fn configuration_catalog_validation_preserves_gemini_zero_write_and_tier_contract() {
    let mut row = price(Some("gemini"));
    row["tier_threshold_tokens"] = serde_json::json!(200000);
    row["input_cost_per_token_above_threshold"] = serde_json::json!(0.000002);
    validate_configuration_catalog_rows(&[row.clone()], &[]).unwrap();
    row["cache_creation_input_token_cost"] = serde_json::json!(0.000001);
    assert!(validate_configuration_catalog_rows(&[row.clone()], &[]).is_err());
    row["cache_creation_input_token_cost"] = serde_json::json!(0);
    row["tier_threshold_tokens"] = serde_json::json!(-1);
    assert!(validate_configuration_catalog_rows(&[row], &[]).is_err());
}

#[test]
fn configuration_catalog_rejects_gemini_alias_and_empty_canonical_keys() {
    for model in ["models/Foo", "Foo", " foo ", "models/", ""] {
        let mut row = price(Some("gemini"));
        row["model"] = serde_json::json!(model);
        assert!(validate_configuration_catalog_rows(&[row], &[]).is_err());
        assert!(
            validate_configuration_catalog_rows(
                &[],
                &[serde_json::json!({"platform":"gemini","model":model})]
            )
            .is_err()
        );
    }
    let mut row = price(Some("gemini"));
    row["model"] = serde_json::json!("foo");
    validate_configuration_catalog_rows(&[row], &[]).unwrap();
}
