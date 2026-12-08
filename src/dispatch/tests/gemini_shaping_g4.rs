use super::*;
use crate::billing::pricing::ModelPricing;
use crate::common::contracts::platform::Platform;
use crate::platform::gemini::request_cache::from_body_and_uri;
use serde_json::{Value, json};

const MODEL: &str = "gemini-2.5-matrix-synthetic";
const STRATEGIES: [PromptCacheStrategyType; 6] = [
    PromptCacheStrategyType::CurrentHighCache,
    PromptCacheStrategyType::BoundedHighCache,
    PromptCacheStrategyType::PrefixTool,
    PromptCacheStrategyType::PrefixToolPlus,
    PromptCacheStrategyType::StableSegmentCache,
    PromptCacheStrategyType::NoCache,
];

fn route_for(strategy: PromptCacheStrategyType, stream: bool) -> DispatchRequest {
    let mut route = test_route(MODEL);
    let body = Bytes::from(
        serde_json::to_vec(&json!({
            "systemInstruction":{"parts":[{"text":"matrix stable prompt ".repeat(1000)}]},
            "contents":[
                {"role":"user","parts":[{"text":"first stable user"}]},
                {"role":"model","parts":[{"text":"history answer"}]},
                {"role":"user","parts":[{"text":"current user"}]}
            ]
        }))
        .unwrap(),
    );
    let action = if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let uri = format!("/gemini/cc/v1beta/models/{MODEL}:{action}?alt=sse")
        .parse()
        .unwrap();
    route.ctx.facts =
        Arc::new(from_body_and_uri(&body, &axum::http::Method::POST, &uri).unwrap()).facts();
    route.ctx.adapter = crate::platform::adapter(Platform::Gemini);
    route.ctx.endpoint = "/matrix/v1beta/models/{model}:generateContent".into();
    route.effective_raw_body = body.clone();
    route.raw_body = body;
    route.request_input_tokens = 10_000;
    route.features.history_sanitize_enabled = false;
    route.prompt_cache_strategy_type = strategy;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::HighCache;
    route.prompt_cache_target_read_ratio = 0.8;
    route.prompt_cache_token_scale = 1.0;
    route.prompt_cache_scale_min_input_tokens = 0;
    route.prompt_cache_cap_jitter_min_tokens = 0;
    route.prompt_cache_cap_jitter_max_tokens = 0;
    route.prompt_cache_creation_control.enabled = false;
    route.cache_hit_shaping_policy = crate::config::CacheHitShapingPolicy::disabled();
    route.prefix_tool_cache_policy.coverage_ratio = 1.0;
    route.prefix_tool_cache_policy.reported_input_min_tokens = 0;
    route.prefix_tool_cache_policy.reported_input_max_tokens = 0;
    route.prefix_tool_plus_cache_policy.coverage_ratio = 1.0;
    route.stable_segment_cache_policy.coverage_ratio = 1.0;
    route.stable_segment_cache_policy.min_total_input_tokens = 1;
    route.stable_segment_cache_policy.min_segment_tokens = 1;
    route
        .stable_segment_cache_policy
        .max_new_creation_tokens_per_request = 0;
    route.stable_segment_cache_policy.reported_input_min_tokens = 0;
    route.stable_segment_cache_policy.reported_input_max_tokens = 0;
    route.reported_usage.default = ReportedUsagePathPolicy {
        final_output_guard_enabled: false,
        final_cache_read_max_tokens: 50_000,
        final_cache_read_jitter_min_tokens: 0,
        final_cache_read_jitter_max_tokens: 0,
        input: ReportedUsageFieldPolicy::preserve(),
        output: ReportedUsageFieldPolicy::preserve(),
        cache_read: ReportedUsageFieldPolicy::preserve(),
        cache_creation: ReportedUsageFieldPolicy::preserve(),
        ..ReportedUsagePathPolicy::default()
    };
    route.zero_usage_repair.input.enabled = false;
    route.zero_usage_repair.output.enabled = false;
    route.reset_preparation_cache();
    route
}

fn pool_for(mode: UsageProjectionMode) -> Account {
    let mut pool = test_pool("https://matrix.invalid", false);
    pool.platform = Platform::Gemini;
    pool.auth_type = AccountAuthType::XGoogApiKey;
    pool.supported_models = vec![MODEL.into()];
    pool.usage_projection_mode = mode;
    pool
}

fn upstream(input: i32, read: i32, output: i32, terminal: bool) -> Value {
    let mut value = json!({"modelVersion":"upstream-matrix","usageMetadata":{
        "promptTokenCount":input+read,"cachedContentTokenCount":read,
        "candidatesTokenCount":output,"totalTokenCount":input+read+output
    }});
    if terminal {
        value["candidates"] = json!([{"finishReason":"STOP"}]);
    }
    value
}

fn assert_closed(value: &Value, usage: CacheUsage) {
    let adapter = crate::platform::adapter(Platform::Gemini);
    assert_eq!(usage.cache_creation_input_tokens, 0);
    assert_eq!(usage.cache_creation_5m_input_tokens, 0);
    assert_eq!(usage.cache_creation_1h_input_tokens, 0);
    assert_eq!(
        usage.total_input_tokens,
        usage
            .input_tokens
            .saturating_add(usage.cache_read_input_tokens)
    );
    assert!(
        usage.input_tokens >= 0 && usage.output_tokens >= 0 && usage.cache_read_input_tokens >= 0
    );
    assert_eq!(
        adapter
            .usage_codec()
            .read_usage_value(&value["usageMetadata"]),
        Some(usage)
    );
    let wire = &value["usageMetadata"];
    assert_eq!(
        wire["totalTokenCount"].as_i64(),
        Some(
            wire["promptTokenCount"].as_i64().unwrap()
                + wire["candidatesTokenCount"].as_i64().unwrap()
                + wire
                    .get("toolUsePromptTokenCount")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                + wire
                    .get("thoughtsTokenCount")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
        )
    );
    for field in [
        "cache_creation_input_tokens",
        "cache_creation",
        "cacheControl",
        "ttl",
    ] {
        assert!(wire.get(field).is_none(), "unexpected wire field {field}");
    }
}

fn stream_value(
    value: Value,
    context: Option<&ExternalUsageProjectionContext>,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    pool: &Account,
) -> Value {
    let event = Bytes::from(format!(
        "data: {}\n\n",
        serde_json::to_string(&value).unwrap()
    ));
    let plan = super::super::stream_runtime::ExternalStreamProcessingPlan::for_pool_with_adapter(
        crate::platform::adapter(Platform::Gemini),
        pool,
        &AccountsConfig::default(),
    );
    let batch = super::super::stream_runtime::process_parsed_sse_event_with_plan_and_transcript(
        crate::dispatch::sse::parse(event),
        context,
        Some(capture),
        None,
        plan,
        None,
        None,
    );
    let mut parsed = crate::dispatch::sse::parse(Bytes::from(batch.bytes));
    crate::dispatch::sse::ensure_joined(&mut parsed);
    parsed
        .joined_value()
        .cloned()
        .expect("one Gemini JSON event")
}

fn round(
    route: &DispatchRequest,
    pool: &Account,
    context: Option<&ExternalUsageProjectionContext>,
    stream: bool,
) -> (Value, ExternalUsageCapture) {
    if stream {
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
            platform: Platform::Gemini,
            ..Default::default()
        }));
        let preview = stream_value(upstream(9000, 0, 90, false), context, &capture, pool);
        assert!(capture.lock().stream_usage.committed.is_none());
        assert_eq!(capture.lock().reported, None);
        assert!(preview["usageMetadata"].is_object());
        let committed = stream_value(upstream(1000, 0, 40, true), context, &capture, pool);
        let frozen = capture.lock().reported.expect("terminal commit");
        let repeated = stream_value(upstream(99999, 999, 999, true), context, &capture, pool);
        assert_eq!(capture.lock().reported, Some(frozen));
        assert_eq!(
            capture.lock().stream_usage.committed.unwrap().reported,
            frozen
        );
        assert_closed(&repeated, frozen);
        let snapshot = capture.lock().clone();
        (committed, snapshot)
    } else {
        let projected = super::super::forward::process_non_stream_response_usage_with_adapter(
            route.ctx.adapter,
            Bytes::from(serde_json::to_vec(&upstream(1000, 0, 40, true)).unwrap()),
            Some(route),
            context,
            std::iter::empty(),
            None,
        );
        assert!(!projected.protocol_contamination);
        (
            serde_json::from_slice(&projected.body).unwrap(),
            projected.usage_capture,
        )
    }
}

#[test]
fn gemini_six_strategy_wire_and_projection_matrix_has_24_real_cases() {
    let mut count = 0;
    for strategy in STRATEGIES {
        for stream in [false, true] {
            for mode in [
                UsageProjectionMode::PassThrough,
                UsageProjectionMode::CurrentPathPolicy,
            ] {
                let mut route = route_for(strategy, stream);
                let pool = pool_for(mode);
                for iteration in 0..2 {
                    let context =
                        build_external_usage_projection_context(&route, &pool, 0, false, 0, 0, 0);
                    assert_eq!(
                        context.is_some(),
                        mode == UsageProjectionMode::CurrentPathPolicy
                    );
                    let (body, capture) = round(&route, &pool, context.as_ref(), stream);
                    let usage = capture.reported.expect("reported usage");
                    assert_closed(&body, usage);
                    assert_eq!(
                        usage.output_tokens, 40,
                        "{strategy:?}/{stream}/{mode:?}/{iteration}"
                    );
                    assert!(usage.cache_read_input_tokens <= 50_000);
                    if mode == UsageProjectionMode::PassThrough {
                        assert_eq!(usage.input_tokens, 1000);
                        assert_eq!(usage.cache_read_input_tokens, 0);
                        assert!(!capture.projected);
                    } else {
                        assert!(capture.projected);
                        assert_eq!(context.as_ref().unwrap().platform, Platform::Gemini);
                        assert_eq!(capture.shaped.unwrap().cache_creation_input_tokens, 0);
                        if strategy == PromptCacheStrategyType::NoCache {
                            assert_eq!(usage.input_tokens, 10_000);
                            assert_eq!(usage.cache_read_input_tokens, 0);
                        } else if iteration == 0 {
                            assert_eq!(
                                usage.cache_read_input_tokens, 0,
                                "cold synthetic cache cannot read"
                            );
                        } else {
                            assert!(
                                usage.cache_read_input_tokens > 0,
                                "second round must hit: {strategy:?}/{stream}"
                            );
                        }
                    }
                    if let Some(context) = context {
                        context.record_success();
                    }
                    route.reset_preparation_cache();
                }
                count += 1;
            }
        }
    }
    assert_eq!(count, 24);
}

#[test]
fn gemini_no_cache_output_uplift_and_platform_cost_floor_have_fixed_results() {
    for stream in [false, true] {
        let route = route_for(PromptCacheStrategyType::NoCache, stream);
        let pool = pool_for(UsageProjectionMode::CurrentPathPolicy);
        route
            .services
            .pricing_catalog
            .upsert_manual_price_for_platform(
                Platform::Gemini,
                MODEL,
                ModelPricing {
                    input_cost_per_token: 1.0,
                    output_cost_per_token: 1.0,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut context =
            build_external_usage_projection_context(&route, &pool, 0, true, 0, 1, 50).unwrap();
        context.raw_input_tokens = 100;
        let mut expensive = upstream(1000, 0, 40, true);
        expensive["usageMetadata"]["totalTokenCount"] = json!(1040);
        let (body, capture) = if stream {
            let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
                platform: Platform::Gemini,
                ..Default::default()
            }));
            let body = stream_value(expensive, Some(&context), &capture, &pool);
            let snapshot = capture.lock().clone();
            (body, snapshot)
        } else {
            let result = super::super::forward::process_non_stream_response_usage_with_adapter(
                route.ctx.adapter,
                Bytes::from(serde_json::to_vec(&expensive).unwrap()),
                Some(&route),
                Some(&context),
                std::iter::empty(),
                None,
            );
            (
                serde_json::from_slice(&result.body).unwrap(),
                result.usage_capture,
            )
        };
        let usage = capture.reported.unwrap();
        assert_closed(&body, usage);
        assert_eq!(usage.output_tokens, 60);
        assert_eq!(usage.input_tokens, 980);
        assert_eq!(usage.cache_read_input_tokens, 0);
    }
}

#[test]
fn gemini_sample_max_without_read_evidence_keeps_input_and_does_not_create_read() {
    for stream in [false, true] {
        let mut baseline = route_for(PromptCacheStrategyType::CurrentHighCache, stream);
        baseline.request_input_tokens = baseline
            .ctx
            .adapter
            .shaping_inputs()
            .input_tokens(&baseline.ctx.facts, &baseline.effective_raw_body);
        baseline.reset_preparation_cache();
        let pool = pool_for(UsageProjectionMode::CurrentPathPolicy);
        let control =
            build_external_usage_projection_context(&baseline, &pool, 0, false, 0, 0, 0).unwrap();
        let (_, expected) = round(&baseline, &pool, Some(&control), stream);
        let mut route = route_for(PromptCacheStrategyType::CurrentHighCache, stream);
        route.request_input_tokens = baseline.request_input_tokens;
        route.reported_usage.default.input = ReportedUsageFieldPolicy::sample_input_max(96);
        route.reset_preparation_cache();
        let context =
            build_external_usage_projection_context(&route, &pool, 0, false, 0, 0, 0).unwrap();
        let (body, capture) = round(&route, &pool, Some(&context), stream);
        let usage = capture.reported.unwrap();
        assert_closed(&body, usage);
        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.input_tokens, expected.reported.unwrap().input_tokens);
        assert!(usage.input_tokens > 96);
        assert_eq!(usage.output_tokens, 40);
    }
}

#[test]
fn gemini_bounded_and_plus_final_caps_limit_warm_reads_without_creation() {
    for stream in [false, true] {
        for strategy in [
            PromptCacheStrategyType::BoundedHighCache,
            PromptCacheStrategyType::PrefixToolPlus,
        ] {
            let mut route = route_for(strategy, stream);
            route.reported_usage.default.final_cache_read_max_tokens = 500;
            route
                .prefix_tool_plus_cache_policy
                .shaping
                .cache_read
                .max_tokens = 500;
            route.prefix_tool_plus_cache_policy.shaping.input.max_tokens = 300;
            route.reset_preparation_cache();
            let pool = pool_for(UsageProjectionMode::CurrentPathPolicy);
            let cold =
                build_external_usage_projection_context(&route, &pool, 0, false, 0, 0, 0).unwrap();
            let _ = round(&route, &pool, Some(&cold), stream);
            cold.record_success();
            route.reset_preparation_cache();
            let warm =
                build_external_usage_projection_context(&route, &pool, 0, false, 0, 0, 0).unwrap();
            let (body, capture) = round(&route, &pool, Some(&warm), stream);
            let usage = capture.reported.unwrap();
            assert_closed(&body, usage);
            assert!(
                (1..=500).contains(&usage.cache_read_input_tokens),
                "{strategy:?}/{stream}: {usage:?}"
            );
            if strategy == PromptCacheStrategyType::PrefixToolPlus {
                assert!(usage.input_tokens <= 300);
            }
        }
    }
}

#[test]
fn gemini_zero_usage_repair_runs_on_first_commit_and_preserves_raw_zero_patch() {
    let mut route = route_for(PromptCacheStrategyType::NoCache, true);
    route.zero_usage_repair.input.enabled = true;
    route.zero_usage_repair.output.enabled = true;
    route.reset_preparation_cache();
    let pool = pool_for(UsageProjectionMode::CurrentPathPolicy);
    let context =
        build_external_usage_projection_context(&route, &pool, 0, false, 0, 0, 0).unwrap();
    let repair = super::super::zero_usage_repair::ZeroUsageRepairContext::for_attempt(
        &route,
        &pool,
        Some(&context),
    )
    .unwrap();
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        platform: Platform::Gemini,
        zero_usage_repair: Some(repair),
        ..Default::default()
    }));
    let preview = stream_value(upstream(0, 0, 0, false), Some(&context), &capture, &pool);
    assert_eq!(preview["usageMetadata"]["candidatesTokenCount"], 0);
    assert!(!capture.lock().usage_estimated);
    assert!(capture.lock().stream_usage.committed.is_none());
    let mut terminal = upstream(0, 0, 0, true);
    terminal["candidates"][0]["content"] =
        json!({"parts":[{"text":"A concrete visible response."}]});
    let body = stream_value(terminal, Some(&context), &capture, &pool);
    let snapshot = capture.lock().clone();
    let reported = snapshot.reported.unwrap();
    assert_closed(&body, reported);
    assert_eq!(reported.input_tokens, 10_000);
    assert!(reported.output_tokens > 0);
    assert!(snapshot.usage_estimated);
    assert_eq!(
        snapshot.raw_upstream_usage.as_ref().unwrap()["promptTokenCount"],
        0
    );
    assert_eq!(
        snapshot.raw_upstream_usage.as_ref().unwrap()["candidatesTokenCount"],
        0
    );
    let raw = snapshot.upstream_usage.snapshot().unwrap();
    assert_eq!(raw.input_tokens, 0);
    assert_eq!(raw.output_tokens, 0);
    let repeated = stream_value(upstream(0, 0, 0, true), Some(&context), &capture, &pool);
    assert_closed(&repeated, reported);
    let passthrough = pool_for(UsageProjectionMode::PassThrough);
    assert!(
        super::super::zero_usage_repair::ZeroUsageRepairContext::for_attempt(
            &route,
            &passthrough,
            None
        )
        .is_none()
    );
}

#[test]
fn gemini_cost_floor_repairs_read_and_never_output_or_creation() {
    for stream in [false, true] {
        let route = route_for(PromptCacheStrategyType::CurrentHighCache, stream);
        let pool = pool_for(UsageProjectionMode::CurrentPathPolicy);
        route
            .services
            .pricing_catalog
            .upsert_manual_price_for_platform(
                Platform::Gemini,
                MODEL,
                ModelPricing {
                    input_cost_per_token: 1.0,
                    output_cost_per_token: 1.0,
                    cache_read_input_token_cost: 0.5,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut context =
            build_external_usage_projection_context(&route, &pool, 0, true, 0, 0, 0).unwrap();
        context.raw_input_tokens = 5;
        context.simulated_usage = None;
        let response = upstream(5, 10, 0, true);
        let (body, capture) = if stream {
            let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
                platform: Platform::Gemini,
                ..Default::default()
            }));
            let body = stream_value(response, Some(&context), &capture, &pool);
            let snapshot = capture.lock().clone();
            (body, snapshot)
        } else {
            let result = super::super::forward::process_non_stream_response_usage_with_adapter(
                route.ctx.adapter,
                Bytes::from(serde_json::to_vec(&response).unwrap()),
                Some(&route),
                Some(&context),
                std::iter::empty(),
                None,
            );
            (
                serde_json::from_slice(&result.body).unwrap(),
                result.usage_capture,
            )
        };
        let usage = capture.reported.unwrap();
        assert_closed(&body, usage);
        assert_eq!(usage.input_tokens, 5);
        assert_eq!(usage.cache_read_input_tokens, 10);
        assert_eq!(usage.output_tokens, 0);
    }
}

#[test]
fn g5_raw_usage_survives_stream_and_nonstream_repair_projection_and_billing_modes() {
    use crate::common::contracts::upstream_usage::RawUsageSource;
    for stream in [false, true] {
        for source in [
            RawUsageSource::LegacyMax,
            RawUsageSource::UpstreamLast,
            RawUsageSource::UpstreamLastMaxCost,
        ] {
            let route = route_for(PromptCacheStrategyType::NoCache, stream);
            let mut pool = pool_for(UsageProjectionMode::CurrentPathPolicy);
            pool.raw_usage_source = source;
            let mut context =
                build_external_usage_projection_context(&route, &pool, 0, true, 0, 1, 50).unwrap();
            context.raw_input_tokens = 100;
            let mut original = upstream(1000, 0, 40, true);
            original["usageMetadata"]["thoughtsTokenCount"] = json!(7);
            original["usageMetadata"]["candidatesTokensDetails"] =
                json!([{"modality":"TEXT","tokenCount":40}]);
            let raw_object = original["usageMetadata"].clone();
            let (body, capture) = if stream {
                let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
                    platform: Platform::Gemini,
                    ..Default::default()
                }));
                let body = stream_value(original, Some(&context), &capture, &pool);
                let snapshot = capture.lock().clone();
                (body, snapshot)
            } else {
                let result = super::super::forward::process_non_stream_response_usage_with_adapter(
                    route.ctx.adapter,
                    Bytes::from(serde_json::to_vec(&original).unwrap()),
                    Some(&route),
                    Some(&context),
                    std::iter::empty(),
                    None,
                );
                (
                    serde_json::from_slice(&result.body).unwrap(),
                    result.usage_capture,
                )
            };
            assert_eq!(capture.raw_upstream_usage.as_ref(), Some(&raw_object));
            assert_ne!(body["usageMetadata"], raw_object);
            assert_eq!(body["usageMetadata"]["candidatesTokenCount"], json!(60));
            assert_eq!(body["usageMetadata"]["thoughtsTokenCount"], json!(11));
            let billing =
                super::super::record::account_billing_from_capture(&route, &pool, capture).unwrap();
            assert_eq!(billing.raw_upstream_usage, Some(raw_object));
            assert_eq!(billing.reported_usage.output_tokens, 71);
            let serialized = serde_json::to_value(&billing).unwrap();
            assert!(serialized.get("rawUpstreamUsage").is_none());
            let reread: AccountBilling = serde_json::from_value(serialized).unwrap();
            assert!(reread.raw_upstream_usage.is_none());
        }
    }
}

#[test]
fn g5_stream_last_raw_object_updates_after_first_reported_commit() {
    let route = route_for(PromptCacheStrategyType::NoCache, true);
    let pool = pool_for(UsageProjectionMode::CurrentPathPolicy);
    let context =
        build_external_usage_projection_context(&route, &pool, 0, true, 0, 1, 50).unwrap();
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        platform: Platform::Gemini,
        ..Default::default()
    }));
    let first = upstream(1000, 0, 40, true);
    stream_value(first, Some(&context), &capture, &pool);
    let committed = capture.lock().reported.unwrap();
    let mut last = upstream(2000, 100, 90, true);
    last["usageMetadata"]["thoughtsTokenCount"] = json!(13);
    last["usageMetadata"]["details"] = json!({"opaque":"kept"});
    let raw = last["usageMetadata"].clone();
    let body = stream_value(last, Some(&context), &capture, &pool);
    let snapshot = capture.lock().clone();
    assert_eq!(snapshot.raw_upstream_usage, Some(raw));
    assert_eq!(snapshot.reported, Some(committed));
    assert_closed(&body, committed);
}
