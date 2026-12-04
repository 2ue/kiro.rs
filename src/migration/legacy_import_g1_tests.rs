use super::*;

fn price(platform: Option<&str>) -> Value {
    let mut value = json!({
        "model":"same", "input_cost_per_token":0.000001, "output_cost_per_token":0.000002,
        "cache_creation_input_token_cost":0, "cache_creation_1h_input_token_cost":0,
        "cache_read_input_token_cost":0, "source":"manual", "source_url":""
    });
    if let Some(platform) = platform {
        value["platform"] = json!(platform);
    }
    value
}

#[test]
fn legacy_model_rows_default_claude_and_preserve_cross_platform_names() {
    let mut report = MigrationReport::default();
    let rows = migrate_models(&[price(None), price(Some("gemini"))], false, &mut report);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["platform"], "claude");
    assert_eq!(rows[1]["platform"], "gemini");
    let mut duplicate = MigrationReport::default();
    migrate_models(&[price(None), price(Some("claude"))], false, &mut duplicate);
    assert!(
        duplicate
            .errors
            .iter()
            .any(|error| error.contains("自然键"))
    );
    let mut unsupported = MigrationReport::default();
    migrate_models(&[price(Some("unknown"))], false, &mut unsupported);
    assert!(!unsupported.errors.is_empty());
}

#[test]
fn legacy_account_import_uses_platform_default_and_checks_final_tuple() {
    let mut report = MigrationReport::default();
    let rows = migrate_accounts(
        &[json!({
            "platform":"gemini", "name":"gemini", "base_url":"https://example.com",
            "api_key":"secret", "header_profile":"generic", "append_beta_query":false
        })],
        &mut report,
    );
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(rows[0]["platform"], "gemini");
    assert_eq!(rows[0]["auth_type"], "x_goog_api_key");
    let mut invalid = MigrationReport::default();
    migrate_accounts(
        &[json!({
            "platform":"gemini", "name":"invalid", "base_url":"https://example.com",
            "api_key":"secret", "auth_type":"bearer", "append_beta_query":true
        })],
        &mut invalid,
    );
    assert!(!invalid.errors.is_empty());
}
