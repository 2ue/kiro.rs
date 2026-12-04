use super::*;
use crate::billing::pricing::ModelPricing;
use crate::common::contracts::usage::{RequestCacheTtl, UsageCapabilities};
use crate::shaping::cost_floor::apply_account_usage_cost_floor;

fn usage(input: i32, read: i32, creation: i32, output: i32) -> CacheUsage {
    CacheUsage {
        total_input_tokens: input + read + creation,
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: creation,
        cache_read_input_tokens: read,
        cache_creation_5m_input_tokens: creation,
        cache_creation_1h_input_tokens: 0,
    }
}
fn price(input: f64, output: f64, read: f64) -> ModelPricing {
    ModelPricing {
        input_cost_per_token: input,
        output_cost_per_token: output,
        cache_read_input_token_cost: read,
        ..Default::default()
    }
}
fn context(platform: Platform, catalog: Arc<PricingCatalog>) -> ExternalUsageProjectionContext {
    ExternalUsageProjectionContext {
        mode: UsageProjectionMode::CurrentPathPolicy,
        platform,
        capabilities: UsageCapabilities {
            has_cache_creation: platform == Platform::Claude,
            has_cache_write_ttl_split: platform == Platform::Claude,
            requires_explicit_cache_marker: platform == Platform::Claude,
        },
        raw_input_tokens: 1000,
        cache_state_enabled: false,
        credential_key: None,
        model: "same-model".into(),
        simulated_usage: None,
        reported_policy: None,
        scope: None,
        prompt_cache: Arc::new(PromptCacheTracker::default()),
        prompt_cache_profile: None,
        prefix_tool_prompt_cache_plan: None,
        stable_segment_prompt_cache_plan: None,
        stable_segment_cache_policy: None,
        prompt_cache_target_read_ratio: 0.9,
        prompt_cache_bounds: PromptCacheBounds::default(),
        prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
        prompt_cache_creation_control: PromptCacheCreationControlConfig::default(),
        pricing_catalog: catalog,
        uplift_percent: 0,
        cost_floor_enabled: true,
        cost_floor_margin_percent: 0,
        output_uplift_min_tokens: 0,
        output_uplift_percent: 0,
        prefix_tool_plus: None,
        bounded_final_caps: false,
        bounded_seed: 1,
        cache_hit_shaping_policy: crate::config::CacheHitShapingPolicy::disabled(),
        cache_ttl_mode: crate::config::CacheTtlMode::default(),
        request_cache_ttl: RequestCacheTtl(None),
        state: Arc::new(SyncMutex::new(ExternalUsageProjectionState::default())),
    }
}
#[test]
fn projection_floor_uses_same_named_platform_price_instead_of_claude_wrapper() {
    let catalog = Arc::new(PricingCatalog::new());
    catalog
        .upsert_manual_price_for_platform(Platform::Claude, "same-model", price(1.0, 100.0, 1.0))
        .unwrap();
    catalog
        .upsert_manual_price_for_platform(Platform::Gemini, "same-model", price(10.0, 1.0, 1.0))
        .unwrap();
    let reported = usage(0, 0, 0, 1);
    let raw = usage(10, 0, 0, 0);
    let gemini = context(Platform::Gemini, catalog.clone());
    let claude = context(Platform::Claude, catalog);
    assert_eq!(
        apply_account_usage_cost_floor(reported, raw, &gemini),
        usage(10, 0, 0, 1)
    );
    assert_eq!(
        apply_account_usage_cost_floor(reported, raw, &claude),
        reported
    );
    assert_eq!(gemini.shaping_pricing().unwrap().input_cost_per_token, 10.0);
    assert_eq!(claude.shaping_pricing().unwrap().input_cost_per_token, 1.0);
}
#[test]
fn gemini_effective_pricing_uses_input_plus_read_and_missing_tier_falls_back() {
    let catalog = Arc::new(PricingCatalog::new());
    let mut pricing = price(1.0, 2.0, 0.1);
    pricing.tier_threshold_tokens = Some(200_000);
    pricing.input_cost_per_token_above_threshold = Some(3.0);
    pricing.cache_read_input_token_cost_above_threshold = Some(0.3);
    catalog
        .upsert_manual_price_for_platform(Platform::Gemini, "same-model", pricing)
        .unwrap();
    let projection = context(Platform::Gemini, catalog);
    assert_eq!(
        projection
            .shaping_pricing()
            .unwrap()
            .effective_for_usage(usage(100_000, 100_000, 0, 0))
            .input_cost_per_token,
        1.0
    );
    let high = projection
        .shaping_pricing()
        .unwrap()
        .effective_for_usage(usage(100_000, 100_001, 0, 0));
    assert_eq!(high.input_cost_per_token, 3.0);
    assert_eq!(high.output_cost_per_token, 2.0);
    assert_eq!(high.cache_read_input_token_cost, 0.3);
    assert_eq!(high.cache_creation_input_token_cost, 0.0);
    assert_eq!(high.cache_creation_1h_input_token_cost, 0.0);
}
#[test]
fn gemini_cache_creation_is_moved_to_input_and_floor_never_repairs_write() {
    let catalog = Arc::new(PricingCatalog::new());
    catalog
        .upsert_manual_price_for_platform(Platform::Gemini, "same-model", price(1.0, 1.0, 0.5))
        .unwrap();
    let mut projection = context(Platform::Gemini, catalog);
    assert_eq!(
        projection.normalize_cache_creation(usage(5, 3, 7, 2)),
        usage(12, 3, 0, 2)
    );
    let mut disabled = projection.clone();
    disabled.cost_floor_enabled = false;
    assert_eq!(
        apply_account_usage_cost_floor(usage(5, 3, 7, 2), usage(0, 0, 0, 0), &disabled),
        usage(12, 3, 0, 2)
    );
    assert_eq!(
        apply_account_usage_cost_floor(usage(0, 0, 0, 0), usage(5, 0, 7, 0), &projection),
        usage(12, 0, 0, 0)
    );
    projection.cache_state_enabled = true;
    projection.reported_policy = crate::shaping::ReportedCacheUsagePolicy::from_path_policy(
        crate::config::ReportedUsagePathPolicy::default(),
        1,
    );
    let repaired =
        apply_account_usage_cost_floor(usage(5, 1, 0, 0), usage(5, 10, 0, 0), &projection);
    assert_eq!(repaired.cache_creation_input_tokens, 0);
    assert_eq!(repaired.cache_creation_5m_input_tokens, 0);
    assert_eq!(repaired.cache_creation_1h_input_tokens, 0);
    assert_eq!(repaired.output_tokens, 0);
    assert!(repaired.cache_read_input_tokens > 1);
}
#[test]
fn gemini_projection_exposes_zero_creation_in_shaped_and_reported_views() {
    let catalog = Arc::new(PricingCatalog::new());
    let mut projection = context(Platform::Gemini, catalog);
    projection.cost_floor_enabled = false;
    projection.simulated_usage = Some(CacheSimulation {
        cache_creation_input_tokens: 700,
        cache_read_input_tokens: 200,
        cache_creation_5m_input_tokens: 700,
        cache_creation_1h_input_tokens: 0,
        split_cached_input: true,
        ..CacheSimulation::default()
    });
    let projected = project_usage(
        Some(usage(1000, 0, 0, 3)),
        3,
        false,
        Some(&projection),
        true,
        None,
    )
    .unwrap();
    assert_eq!(projected.shaped, usage(800, 200, 0, 3));
    assert_eq!(projected.reported, usage(800, 200, 0, 3));
}

#[test]
fn gemini_plus_cost_floor_applies_tier_to_each_actual_usage() {
    let catalog = Arc::new(PricingCatalog::new());
    let mut pricing = price(1.0, 1.0, 0.1);
    pricing.tier_threshold_tokens = Some(200_000);
    pricing.input_cost_per_token_above_threshold = Some(3.0);
    catalog
        .upsert_manual_price_for_platform(Platform::Gemini, "same-model", pricing)
        .unwrap();
    let projection = context(Platform::Gemini, catalog);
    let mut policy = crate::config::PrefixToolPlusCachePolicy::default();
    policy.shaping.min_cost_ratio = 1.0;
    let shaper =
        crate::shaping::prefix_tool_plus::PrefixToolPlusShaper::new(policy, true, 200_001, 1);
    let base = usage(0, 0, 0, 0);
    let raw = usage(200_001, 0, 0, 0);
    let shaped = shaper.finalize_for_platform(
        base,
        base,
        projection.shaping_pricing(),
        raw,
        Platform::Gemini,
    );
    assert_eq!(shaped.input_tokens, 600_003);
    assert!(
        projection
            .pricing_catalog
            .estimate_for_platform(Platform::Gemini, "same-model", shaped)
            .cost_usd
            >= 600_003.0
    );
    assert_eq!(shaped.cache_creation_input_tokens, 0);
}

#[test]
fn projection_template_preserves_selected_platform_into_account_context() {
    let catalog = Arc::new(PricingCatalog::new());
    let source = context(Platform::Gemini, catalog.clone());
    let policy = crate::shaping::policy::ResolvedShapingPolicy::compile(
        crate::config::ResolvedCacheRoutePolicy {
            policy: crate::config::CacheRoutePolicy {
                cache_type: crate::config::PromptCacheStrategyType::NoCache,
                ..crate::config::Config::default().legacy_cache_route_policy_default()
            },
            namespace: None,
        },
        true,
    );
    let template = crate::shaping::projection_template::build_template(
        crate::shaping::projection_template::ProjectionTemplateInput {
            policy: &policy,
            platform: Platform::Gemini,
            capabilities: source.capabilities,
            stream: true,
            model: "same-model".into(),
            raw_input_tokens: 3000,
            prompt_cache_supported: true,
            stable_conversation_id: None,
            min_cacheable_tokens: 2048,
            ignored_keys: &[],
            canonicalization_mode: crate::common::cache_value::CacheCanonicalizationMode::Exact,
            implicit_cache_profile: false,
            request_cache_ttl: RequestCacheTtl(None),
            prompt_cache: source.prompt_cache.clone(),
            prompt_cache_creation_controller: source.prompt_cache_creation_controller.clone(),
            pricing_catalog: catalog,
            uplift_percent: 0,
            cost_floor_enabled: false,
            cost_floor_margin_percent: 0,
            output_uplift_min_tokens: 0,
            output_uplift_percent: 0,
        },
        |_| None,
        || false,
    )
    .unwrap();
    let account = template.context_for_account(UsageProjectionMode::CurrentPathPolicy, None);
    assert_eq!(account.platform, Platform::Gemini);
    assert!(!account.capabilities.has_cache_creation);
}

#[test]
fn gemini_plus_creation_only_controls_do_not_change_any_projection_view() {
    use crate::config::prefix_tool_plus::UsageShapingProfileMode;
    use crate::config::{PrefixToolPlusCachePolicy, SuppressedCreationTarget, UsageFieldShaping};

    for platform in [Platform::Gemini, Platform::Claude] {
        for (stream, small) in [(true, false), (false, false), (true, true)] {
            let run = |changed: bool| {
                let mut projection = context(platform, Arc::new(PricingCatalog::new()));
                projection.cost_floor_enabled = false;
                projection.simulated_usage = Some(CacheSimulation {
                    cache_creation_input_tokens: 700,
                    cache_read_input_tokens: 200,
                    cache_creation_5m_input_tokens: 700,
                    split_cached_input: true,
                    ..Default::default()
                });
                let mut policy = PrefixToolPlusCachePolicy::default();
                policy.shaping.input.multiplier = 2.0;
                policy.shaping.cache_read.multiplier = 3.0;
                policy.creation_frequency.enabled = false;
                if changed {
                    policy.shaping.cache_creation = UsageFieldShaping {
                        multiplier: 10.0,
                        jitter_ratio: 0.5,
                        min_tokens: 3000,
                        max_tokens: 4000,
                        max_jitter_tokens: 100,
                    };
                    policy.creation_frequency.enabled = true;
                    policy.suppressed_creation_target = SuppressedCreationTarget::Drop;
                    projection.cache_ttl_mode = crate::config::CacheTtlMode::Force1h;
                }
                if !stream {
                    policy.non_stream.mode = UsageShapingProfileMode::Custom;
                    policy.non_stream.profile = policy.shaping;
                }
                if small {
                    policy.small_request.enabled = true;
                    policy.small_request.max_input_tokens = 2000;
                    policy.small_request.mode = UsageShapingProfileMode::Custom;
                    policy.small_request.profile = policy.shaping;
                }
                projection.prefix_tool_plus = Some(ExternalPrefixToolPlusProjection {
                    policy,
                    stream,
                    raw_input_tokens: 1000,
                    seed: 11,
                });
                project_usage(
                    Some(usage(1000, 0, 0, 3)),
                    3,
                    false,
                    Some(&projection),
                    false,
                    None,
                )
                .unwrap()
            };
            let original = run(false);
            let changed = run(true);
            if platform == Platform::Gemini {
                assert_eq!(original.shaped, usage(1600, 600, 0, 3));
                assert_eq!(original.reported, usage(1600, 600, 0, 3));
                assert_eq!(changed, original, "stream={stream}, small={small}");
            } else {
                assert_eq!(original.shaped, usage(200, 600, 700, 3));
                assert_ne!(changed.shaped, original.shaped);
            }
        }
    }
}

#[test]
fn gemini_floor_falls_back_to_input_when_read_is_capped_or_free() {
    for read_price in [0.0, 0.5] {
        let catalog = Arc::new(PricingCatalog::new());
        for platform in [Platform::Gemini, Platform::Claude] {
            catalog
                .upsert_manual_price_for_platform(
                    platform,
                    "same-model",
                    price(1.0, 1.0, read_price),
                )
                .unwrap();
        }
        for platform in [Platform::Gemini, Platform::Claude] {
            let mut projection = context(platform, catalog.clone());
            projection.cache_state_enabled = true;
            projection.reported_policy = ReportedCacheUsagePolicy::from_path_policy(
                crate::config::ReportedUsagePathPolicy {
                    final_cache_read_max_tokens: 1,
                    ..Default::default()
                },
                1,
            );
            let reported = usage(5, 1, 0, 0);
            let repaired =
                apply_account_usage_cost_floor(reported, usage(10, 10, 0, 0), &projection);
            if platform == Platform::Gemini {
                let expected_input = if read_price == 0.0 { 10 } else { 15 };
                assert_eq!(repaired, usage(expected_input, 1, 0, 0));
            } else {
                assert_eq!(repaired, reported);
            }
        }
    }
}

#[test]
fn gemini_floor_keeps_input_caps_when_read_cannot_cover_the_floor() {
    let catalog = Arc::new(PricingCatalog::new());
    catalog
        .upsert_manual_price_for_platform(Platform::Gemini, "same-model", price(1.0, 1.0, 0.0))
        .unwrap();
    let mut projection = context(Platform::Gemini, catalog);
    projection.cache_state_enabled = true;
    let policy = crate::config::ReportedUsagePathPolicy {
        final_cache_read_max_tokens: 1,
        input: crate::config::ReportedUsageFieldPolicy::sample_max(7),
        ..crate::config::ReportedUsagePathPolicy::default()
    };
    projection.reported_policy = ReportedCacheUsagePolicy::from_path_policy(policy, 1);
    let repaired =
        apply_account_usage_cost_floor(usage(5, 1, 0, 0), usage(10, 10, 0, 0), &projection);
    assert!((5..=7).contains(&repaired.input_tokens));
    assert_eq!(repaired.cache_read_input_tokens, 1);
    assert_eq!(repaired.cache_creation_input_tokens, 0);
    assert_eq!(repaired.output_tokens, 0);
}
