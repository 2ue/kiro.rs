use super::*;

#[test]
fn external_failure_standard_usage_keeps_diagnostic_input_and_zeroes_billable_fields() {
    let huge_usage = AccountUsageSnapshot {
        total_input_tokens: 2_648_439,
        input_tokens: 1_100_000,
        billable_input_tokens: 1_100_000,
        output_tokens: 77,
        cache_creation_input_tokens: 1_300_180,
        cache_read_input_tokens: 1_200_000,
        cache_creation_5m_input_tokens: 700_000,
        cache_creation_1h_input_tokens: 600_180,
    };

    for status in [
        UsageRecordStatus::Error,
        UsageRecordStatus::StreamError,
        UsageRecordStatus::UpstreamTimeout,
        UsageRecordStatus::ClientDropped,
    ] {
        let standard_usage =
            external_standard_usage_for_status(status, 2_648_439, Some(huge_usage));
        assert_eq!(
            standard_usage.total_input_tokens, 2_648_439,
            "status={status:?}"
        );
        assert_eq!(standard_usage.input_tokens, 0, "status={status:?}");
        assert_eq!(standard_usage.billable_input_tokens, 0, "status={status:?}");
        assert_eq!(standard_usage.output_tokens, 0, "status={status:?}");
        assert_eq!(
            standard_usage.cache_creation_input_tokens, 0,
            "status={status:?}"
        );
        assert_eq!(
            standard_usage.cache_read_input_tokens, 0,
            "status={status:?}"
        );
    }

    let success_missing_usage =
        external_standard_usage_for_status(UsageRecordStatus::Success, 2_648_439, None);
    assert_eq!(success_missing_usage.total_input_tokens, 2_648_439);
    assert_eq!(success_missing_usage.input_tokens, 2_648_439);
    assert_eq!(success_missing_usage.billable_input_tokens, 2_648_439);
    assert_eq!(success_missing_usage.output_tokens, 0);

    let success_reported_usage =
        external_standard_usage_for_status(UsageRecordStatus::Success, 2_648_439, Some(huge_usage));
    assert_eq!(success_reported_usage, huge_usage);
}

#[test]
fn account_billing_matches_dashed_opus_request_to_dotted_pricing_model() {
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"OK"}],"usage":{"input_tokens":100,"output_tokens":10,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
    );
    let route = test_route("claude-opus-4-8");
    route.services.pricing_catalog.upsert_manual_price(
        "claude-opus-4.8",
        crate::billing::pricing::ModelPricing {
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
    let pool = test_pool("http://pool.example.com", false);

    let projected =
        process_non_stream_response_usage(body, Some(&route), None, std::iter::empty::<String>());
    let billing = account_billing_from_capture(&route, &pool, projected.usage_capture)
        .expect("billing should be captured");

    assert!(billing.pricing_available);
    assert_eq!(billing.pricing_model.as_deref(), Some("claude-opus-4.8"));
    assert!(billing.billable_cost_usd > 0.0);
    assert!((billing.billable_cost_usd - 0.00101).abs() < f64::EPSILON);
}

#[test]
fn account_billing_pass_through_uses_reported_cost_without_floor() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":1000,"output_tokens":20,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let projected = maybe_project_non_stream_usage(body, None);
    let route = test_route("claude-sonnet-4-5");
    let pool = test_pool("http://pool.example.com", false);
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");

    assert!(billing.pricing_available);
    assert!(!billing.cost_floor_applied);
    assert!((billing.raw_cost_usd - billing.shaped_cost_usd).abs() < f64::EPSILON);
    assert!((billing.raw_cost_usd - billing.uplifted_cost_usd).abs() < f64::EPSILON);
    assert!(billing.profit_usd.abs() < f64::EPSILON);
    assert!((billing.raw_cost_usd - billing.reported_cost_usd).abs() < f64::EPSILON);
    assert!((billing.billable_cost_usd - billing.reported_cost_usd).abs() < f64::EPSILON);
}

#[test]
fn account_billing_tracks_raw_shaped_uplifted_costs() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 25);
    let projected = maybe_project_non_stream_usage(body, projection.as_ref());
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");

    assert!(billing.pricing_available);
    assert!(billing.raw_cost_usd > billing.shaped_cost_usd);
    assert!(billing.uplifted_cost_usd > billing.shaped_cost_usd);
    assert!((billing.reported_cost_usd - billing.uplifted_cost_usd).abs() < f64::EPSILON);
    assert!((billing.billable_cost_usd - billing.uplifted_cost_usd).abs() < f64::EPSILON);
    assert!(
        (billing.profit_usd - (billing.uplifted_cost_usd - billing.raw_cost_usd)).abs()
            < 0.000000001
    );
}

#[test]
fn account_billing_uses_output_uplift_as_final_reported_cost() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":1000,"output_tokens":1200,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/claude/v1/messages".to_string();
    route.reported_usage = ReportedUsageConfig::default();
    disable_path_output_postprocess(&mut route);
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_output_uplift(&route, &pool, 0, false, 10, 1_000, 50)
        .expect("projection");

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");

    assert!(billing.pricing_available);
    assert_eq!(billing.raw_usage.output_tokens, 1200);
    assert_eq!(billing.shaped_usage.output_tokens, 1200);
    assert_eq!(
        billing.reported_usage.output_tokens,
        uplift_tokens(1200, 50)
    );
    assert!(billing.uplifted_cost_usd > billing.shaped_cost_usd);
    assert!((billing.reported_cost_usd - billing.uplifted_cost_usd).abs() < f64::EPSILON);
    assert!((billing.billable_cost_usd - billing.uplifted_cost_usd).abs() < f64::EPSILON);
}

#[test]
fn external_record_usage_source_prefers_request_estimate_for_estimated_billing() {
    let route = test_route("claude-opus-4-6");
    let pool = test_pool("http://pool.example.com", false);

    let estimated = process_non_stream_response_usage(
        Bytes::from_static(
            br#"{"id":"chatcmpl_fake","choices":[{"message":{"role":"assistant","content":"OK"}}]}"#,
        ),
        Some(&route),
        None,
        std::iter::empty::<String>(),
    );
    let estimated_billing = account_billing_from_capture(&route, &pool, estimated.usage_capture)
        .expect("estimated billing");
    assert!(estimated_billing.usage_estimated);
    assert_eq!(
        external_record_usage_source(Some(&estimated_billing), true),
        UsageSource::RequestEstimate
    );

    let projected_route = test_route("claude-opus-4-6");
    let mut projected_pool = test_pool("http://pool.example.com", false);
    projected_pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&projected_route, &projected_pool, 0).expect("projection");
    let projected = maybe_project_non_stream_usage(
        Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":1000,"output_tokens":20,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        ),
        Some(&projection),
    );
    let projected_billing =
        account_billing_from_capture(&projected_route, &projected_pool, projected.usage_capture)
            .expect("projected billing");
    assert!(projected_billing.usage_projection_applied);
    assert_eq!(
        external_record_usage_source(Some(&projected_billing), true),
        UsageSource::LocalPromptCache
    );

    let passthrough = maybe_project_non_stream_usage(
        Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":1000,"output_tokens":20,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        ),
        None,
    );
    let passthrough_billing =
        account_billing_from_capture(&route, &pool, passthrough.usage_capture)
            .expect("passthrough billing");
    assert_eq!(
        external_record_usage_source(Some(&passthrough_billing), true),
        UsageSource::UpstreamMetadata
    );
}

#[test]
fn raw_passthrough_failure_keeps_estimated_total_input_but_zeroes_billable_usage() {
    let route = raw_test_route(
        br#"{"model":"claude-sonnet-5","max_tokens":64,"stream":false,"messages":[{"role":"user","content":"hello from raw passthrough"}],"system":"You are concise."}"#,
    );
    let estimated = estimated_external_request_input_tokens(&route, None);
    assert!(estimated > 0);

    let standard_usage =
        external_standard_usage_for_status(UsageRecordStatus::Error, estimated, None);
    assert_eq!(standard_usage.total_input_tokens, estimated);
    assert_eq!(standard_usage.input_tokens, 0);
    assert_eq!(standard_usage.billable_input_tokens, 0);
    assert_eq!(standard_usage.output_tokens, 0);
    assert_eq!(standard_usage.cache_creation_input_tokens, 0);
    assert_eq!(standard_usage.cache_read_input_tokens, 0);
}
