use super::*;

#[test]
fn no_model_acceptance_policy_distinguishes_empty_platform_from_saturated_accounts() {
    let gemini = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let claude = crate::platform::adapter(crate::platform::Platform::Claude).error_classifier();
    use crate::platform::errors::UpstreamErrorClassifier;
    assert!(gemini.model_precheck_rejects(0, false));
    assert!(gemini.model_precheck_rejects(2, false));
    assert!(!gemini.model_precheck_rejects(2, true));
    assert!(!claude.model_precheck_rejects(0, false));
    assert!(claude.model_precheck_rejects(2, false));
    assert!(!claude.model_precheck_rejects(2, true));
}

#[test]
fn model_precheck_final_error_keeps_claude_model_text_but_gemini_fixed404() {
    let gemini = crate::platform::gemini::classifier::GeminiUpstreamErrorClassifier;
    let claude = crate::platform::adapter(crate::platform::Platform::Claude).error_classifier();
    let error = external_model_precheck_final_error(&gemini, "private-project-model", "err-model");
    assert_eq!(error.status, StatusCode::NOT_FOUND);
    assert_eq!(error.route_error_type, "model_not_found");
    assert_eq!(error.message, envelope::PUBLIC_MODEL_UNAVAILABLE_MESSAGE);
    assert!(!error.message.contains("private-project-model"));
    let legacy = external_model_precheck_final_error(claude, "claude-sonnet-test", "err-model");
    assert_eq!(legacy.message, "model: claude-sonnet-test");
}

#[test]
fn precheck_facts_isolate_platform_and_model_without_treating_capacity_as_absence() {
    let mut route = crate::dispatch::tests::test_route("gemini-test");
    route.ctx.facts.platform = Platform::Gemini;
    route.ctx.endpoint = "/cc/v1beta/models/gemini-test:generateContent".to_string();
    let mut config = AccountsConfig::default();
    config.routes.route_mut("/cc").platforms.gemini.enabled = true;
    let mut claude = crate::dispatch::tests::test_pool("https://example.com", false);
    claude.platform = Platform::Claude;
    claude.supported_models = vec!["gemini-test".into()];
    assert_eq!(model_precheck_facts(&[claude], &route, &config), (0, false));
    let mut gemini = crate::dispatch::tests::test_pool("https://example.com", false);
    gemini.platform = Platform::Gemini;
    gemini.model_filter_mode = crate::common::contracts::models::ModelFilterMode::Allowlist;
    gemini.supported_models = vec!["gemini-test".into()];
    assert_eq!(
        model_precheck_facts(&[gemini.clone()], &route, &config),
        (1, true)
    );
    gemini.max_concurrent_requests = 1;
    gemini.auto_disabled = true;
    assert_eq!(
        model_precheck_facts(&[gemini.clone()], &route, &config),
        (1, true)
    );
    gemini.auto_disabled = false;
    gemini.supported_models = vec!["another-model".into()];
    assert_eq!(
        model_precheck_facts(&[gemini.clone()], &route, &config),
        (1, false)
    );
    gemini.enabled = false;
    assert_eq!(model_precheck_facts(&[gemini], &route, &config), (0, false));
}
