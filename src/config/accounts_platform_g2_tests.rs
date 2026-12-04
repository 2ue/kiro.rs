use super::*;

#[test]
fn dual_platform_capacity_overrides_follow_live_defaults_per_field_and_preserve_zero() {
    let mut config: AccountsConfig = serde_json::from_value(serde_json::json!({
        "globalMaxConcurrentRequests": 17,
        "maxQueuedRequests": 23,
        "platforms": {
            "claude": {"globalMaxConcurrentRequests": 5},
            "gemini": {"maxQueuedRequests": 0}
        }
    }))
    .unwrap();
    validate_accounts_config(&config).unwrap();
    assert_eq!(
        config.effective_global_max_concurrent_requests(Platform::Claude),
        5
    );
    assert_eq!(config.effective_max_queued_requests(Platform::Claude), 23);
    assert_eq!(
        config.effective_global_max_concurrent_requests(Platform::Gemini),
        17
    );
    assert_eq!(config.effective_max_queued_requests(Platform::Gemini), 0);

    config.global_max_concurrent_requests = 31;
    config.max_queued_requests = 37;
    assert_eq!(
        config.effective_global_max_concurrent_requests(Platform::Claude),
        5
    );
    assert_eq!(config.effective_max_queued_requests(Platform::Claude), 37);
    assert_eq!(
        config.effective_global_max_concurrent_requests(Platform::Gemini),
        31
    );
    assert_eq!(config.effective_max_queued_requests(Platform::Gemini), 0);

    config
        .platforms
        .get_mut(&Platform::Gemini)
        .unwrap()
        .global_max_concurrent_requests = Some(0);
    let restored: AccountsConfig =
        serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
    assert_eq!(restored, config);
    assert_eq!(
        restored.effective_global_max_concurrent_requests(Platform::Gemini),
        0
    );
    assert_eq!(restored.effective_max_queued_requests(Platform::Gemini), 0);
    assert_eq!(
        restored.effective_global_max_concurrent_requests(Platform::Claude),
        5
    );
    assert_eq!(restored.effective_max_queued_requests(Platform::Claude), 37);
}
