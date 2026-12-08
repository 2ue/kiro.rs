use super::*;

fn projection_context_with_cost_floor(
    route: &DispatchRequest,
    pool: &Account,
    uplift_percent: u32,
) -> Option<ExternalUsageProjectionContext> {
    projection_context_with_cost_floor_margin(route, pool, uplift_percent, 10)
}

fn projection_context_with_cost_floor_margin(
    route: &DispatchRequest,
    pool: &Account,
    uplift_percent: u32,
    cost_floor_margin_percent: u32,
) -> Option<ExternalUsageProjectionContext> {
    projection_context_with_output_uplift(
        route,
        pool,
        uplift_percent,
        true,
        cost_floor_margin_percent,
        0,
        0,
    )
}

fn configure_usage_projection_test_path(
    route: &mut DispatchRequest,
    policy: ReportedUsagePathPolicy,
) {
    route.ctx.endpoint = "/usage-policy/v1/messages".to_string();
    route.reported_usage.default = policy;
    route.reset_preparation_cache();
}

fn event_usage_i64(event: &str, key: &str) -> i64 {
    event
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("data:"))
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json.trim()).ok())
        .and_then(|value| value.get("usage").and_then(|usage| usage.get(key)).cloned())
        .and_then(|value| value.as_i64())
        .expect("usage field")
}

fn assert_projected_cache_creation_consistent(usage: &serde_json::Value) {
    let aggregate = usage["cache_creation_input_tokens"]
        .as_i64()
        .expect("cache_creation_input_tokens");
    let five_min = usage["cache_creation"]["ephemeral_5m_input_tokens"]
        .as_i64()
        .expect("ephemeral_5m_input_tokens");
    let one_hour = usage["cache_creation"]["ephemeral_1h_input_tokens"]
        .as_i64()
        .expect("ephemeral_1h_input_tokens");

    assert_eq!(aggregate, five_min + one_hour);
}

#[test]
fn bounded_high_cache_external_projection_drops_creation_when_suppressed() {
    // 第一次写入放行后，紧接着的请求被 creation control 拦下：即使计费补偿想补写入，
    // 最终写入也必须为 0。
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":2000,"output_tokens":40,"cache_creation_input_tokens":60000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_strategy_type = PromptCacheStrategyType::BoundedHighCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::HighCache;
    route.prompt_cache_creation_control = PromptCacheCreationControlConfig {
        enabled: true,
        min_creation_interval_secs: 3_600,
        max_creation_tokens_per_event: 30_000,
        ..PromptCacheCreationControlConfig::default()
    };
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(500),
            ..ReportedUsagePathPolicy::default()
        },
    );
    payload_mut(&mut route).metadata = Some(Metadata {
        user_id: Some(
            "user_test_account__session_8c3d2e1f-5a6b-4c7d-9e8f-0a1b2c3d4e5f".to_string(),
        ),
    });
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let first = projection_context_with_cost_floor(&route, &pool, 0).expect("first projection");
    let _ = maybe_project_non_stream_usage(body.clone(), Some(&first));
    first.record_success();
    let second = projection_context_with_cost_floor(&route, &pool, 0).expect("second projection");
    let projected = maybe_project_non_stream_usage(body, Some(&second));
    let reported = projected.usage_capture.reported.expect("reported usage");
    // 6s 内第二次写入被 min_creation_interval 拦下：计费补偿不能把写入加回来。
    assert_eq!(reported.cache_creation_input_tokens, 0, "{reported:?}");
    assert!(reported.input_tokens <= 500, "{reported:?}");
}

#[test]
fn bounded_high_cache_external_projection_never_leaves_bounds() {
    // 上游返回真实 cache_creation、开启计费下限：账号投影最终 usage 仍在上下限内，
    // 读取不超过原始输入 × maxReadMultiplier，非零读写不低于最小值。
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":2000,"output_tokens":40,"cache_creation_input_tokens":60000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_strategy_type = PromptCacheStrategyType::BoundedHighCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::HighCache;
    // 放大到原始输入的 3 倍、目标读取 99%：读取会超过 maxReadMultiplier=1 的上限。
    route.prompt_cache_token_scale = 3.0;
    route.prompt_cache_scale_min_input_tokens = 0;
    route.prompt_cache_target_read_ratio = 0.99;
    route.cache_hit_shaping_policy = crate::config::CacheHitShapingPolicy {
        enabled: true,
        target_hit_ratio: 0.95,
        ratio_jitter: 0.04,
        min_cache_read_tokens: 1_024,
        min_cache_creation_tokens: 1_024,
        min_cost_ratio: 1.0,
        max_read_multiplier: 1.0,
        min_creation_ratio: 0.0,
        read_aware_cost_floor: false,
        cost_floor_top_up_input: true,
    };
    route.prompt_cache_creation_control = PromptCacheCreationControlConfig {
        enabled: true,
        max_creation_tokens_per_event: 30_000,
        ..PromptCacheCreationControlConfig::default()
    };
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy {
                move_delta_to_cache_read: true,
                ..ReportedUsageFieldPolicy::sample_input_max(500)
            },
            ..ReportedUsagePathPolicy::default()
        },
    );
    payload_mut(&mut route).metadata = Some(Metadata {
        user_id: Some(
            "user_test_account__session_7b2c1d0e-4f5a-4b6c-8d7e-9f0a1b2c3d4e".to_string(),
        ),
    });
    payload_mut(&mut route).system = Some(vec![SystemMessage {
        text: "stable bounded external prompt ".repeat(700),
        cache_control: Some(serde_json::json!({"type": "ephemeral"})),
    }]);
    refresh_test_route_derived_state(&mut route);
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let mut saw_read = false;
    for round in 0..6 {
        let projection =
            projection_context_with_cost_floor(&route, &pool, 30).expect("bounded projection");
        let projected = maybe_project_non_stream_usage(body.clone(), Some(&projection));
        let reported = projected.usage_capture.reported.expect("reported usage");
        let raw_input = projection.raw_input_tokens.max(1);
        assert!(
            (1..=500).contains(&reported.input_tokens),
            "round {round}: {reported:?}"
        );
        assert!(
            reported.cache_creation_input_tokens <= 30_000,
            "round {round}: {reported:?}"
        );
        assert!(
            reported.cache_read_input_tokens <= raw_input,
            "round {round}: read {} raw {raw_input}",
            reported.cache_read_input_tokens
        );
        for value in [
            reported.cache_read_input_tokens,
            reported.cache_creation_input_tokens,
        ] {
            assert!(value == 0 || value >= 1_024, "round {round}: {reported:?}");
        }
        if round > 0 {
            saw_read |= reported.cache_read_input_tokens > 0;
        }
        projection.record_success();
        payload_mut(&mut route).messages.extend([
            Message {
                role: "assistant".to_string(),
                content: serde_json::json!("ready"),
            },
            Message {
                role: "user".to_string(),
                content: serde_json::json!(format!("continue bounded round {round}")),
            },
        ]);
        refresh_test_route_derived_state(&mut route);
    }
    assert!(saw_read, "later rounds should hit the local prefix");
}

/// Accounts resolve the write TTL from the route mode; "channel first" follows a channel
/// that reported a 1-hour write and otherwise falls back to the request marker.
#[test]
fn account_cache_ttl_modes_follow_route_and_channel() {
    use crate::config::CacheTtlMode;
    let channel_1h = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":0,"output_tokens":135,"cache_creation_input_tokens":1998336,"cache_read_input_tokens":17,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":1998336}}}

"#;
    let channel_5m = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":0,"output_tokens":135,"cache_creation_input_tokens":1998336,"cache_read_input_tokens":17,"cache_creation":{"ephemeral_5m_input_tokens":1998336,"ephemeral_1h_input_tokens":0}}}

"#;
    let split = |mode: CacheTtlMode, request_ttl: Option<&str>, event: &[u8]| {
        let mut route = test_route("claude-opus-4-8");
        payload_mut(&mut route).stream = true;
        if let Some(ttl) = request_ttl {
            payload_mut(&mut route).system.as_mut().unwrap()[0].cache_control =
                Some(serde_json::json!({"type": "ephemeral", "ttl": ttl}));
        }
        route.cache_ttl_mode = mode;
        let mut pool = test_pool("http://pool.example.com", false);
        pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
        let projection = projection_context(&route, &pool, 0).expect("projection");
        let projected = rewrite_sse_event_usage(event, Some(&projection), None);
        let value = event_data_value(&projected);
        let usage = value["usage"].clone();
        assert_projected_cache_creation_consistent(&usage);
        let total = usage["cache_creation_input_tokens"].as_i64().unwrap();
        assert!(total > 0, "{usage}");
        let hour = usage["cache_creation"]["ephemeral_1h_input_tokens"]
            .as_i64()
            .unwrap();
        if hour == total {
            "1h"
        } else {
            assert_eq!(hour, 0, "{usage}");
            "5m"
        }
    };

    // Channel-first: the channel's 1h wins even over an explicit 5m request.
    assert_eq!(
        split(
            CacheTtlMode::UpstreamThenRequestDefault5m,
            Some("5m"),
            channel_1h
        ),
        "1h"
    );
    // A channel that reported only 5m counts as unmarked: follow the request, else 5m.
    assert_eq!(
        split(
            CacheTtlMode::UpstreamThenRequestDefault5m,
            Some("1h"),
            channel_5m
        ),
        "1h"
    );
    assert_eq!(
        split(CacheTtlMode::UpstreamThenRequestDefault5m, None, channel_5m),
        "5m"
    );
    // The other modes ignore the channel.
    assert_eq!(
        split(CacheTtlMode::FollowRequestDefault5m, None, channel_1h),
        "5m"
    );
    assert_eq!(
        split(CacheTtlMode::FollowRequestDefault1h, None, channel_5m),
        "1h"
    );
    assert_eq!(split(CacheTtlMode::Force5m, Some("1h"), channel_1h), "5m");
    assert_eq!(split(CacheTtlMode::Force1h, Some("5m"), channel_5m), "1h");
}

#[test]
fn account_cache_ttl_only_changes_downstream_usage_and_upstream_is_always_5m() {
    use crate::config::CacheTtlMode::*;
    let response = json!({
        "type":"message", "content":[],
        "usage":{"input_tokens":12,"output_tokens":135,"cache_creation_input_tokens":2000,
            "cache_read_input_tokens":17,"cache_creation":{"ephemeral_5m_input_tokens":2000,"ephemeral_1h_input_tokens":0}}
    });
    for mode in [
        FollowRequestDefault5m,
        FollowRequestDefault1h,
        Force5m,
        Force1h,
        UpstreamThenRequestDefault5m,
    ] {
        for request_ttl in [None, Some("5m"), Some("1h")] {
            let mut marker = json!({"type":"ephemeral"});
            if let Some(ttl) = request_ttl {
                marker["ttl"] = json!(ttl);
            }
            for stream in [false, true] {
                let raw = Bytes::from(
                    serde_json::to_vec(&json!({
                        "model":"claude-opus-4-8","max_tokens":512,"stream":stream,
                        "cache_control":marker,
                        "system":[{"type":"text","text":"stable cache prompt ".repeat(8000),
                            "cache_control":marker}],
                        "messages":[{"role":"user","content":"hello"}]
                    }))
                    .unwrap(),
                );
                let mut route = raw_test_route(&raw);
                route.cache_ttl_mode = mode;
                for projection_mode in [
                    UsageProjectionMode::CurrentPathPolicy,
                    UsageProjectionMode::PassThrough,
                ] {
                    let mut pool = test_pool("http://pool.example.com", false);
                    pool.usage_projection_mode = projection_mode;
                    let prepared = account_prepare_request(&route, &pool).unwrap();
                    let outbound: serde_json::Value =
                        serde_json::from_slice(&prepared.body).unwrap();
                    assert_eq!(outbound["cache_control"]["ttl"], "5m");
                    assert_eq!(outbound["system"][0]["cache_control"]["ttl"], "5m");
                    assert_eq!(route.effective_raw_body, raw);
                    let projection = projection_context(&route, &pool, 0);
                    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
                    let (usage, billing) = if stream {
                        let event = format!(
                            "event: message_delta\ndata: {}\n\n",
                            json!({"type":"message_delta","usage":response["usage"]})
                        );
                        let rewritten = rewrite_sse_event_usage(
                            event.as_bytes(),
                            projection.as_ref(),
                            Some(&capture),
                        );
                        (
                            event_data_value(&rewritten)["usage"].clone(),
                            account_billing_from_capture_ref(&route, &pool, &capture),
                        )
                    } else {
                        let body = process_non_stream_response_usage(
                            Bytes::from(serde_json::to_vec(&response).unwrap()),
                            Some(&route),
                            projection.as_ref(),
                            std::iter::empty::<String>(),
                        );
                        let usage = serde_json::from_slice::<serde_json::Value>(&body.body)
                            .unwrap()["usage"]
                            .clone();
                        (
                            usage,
                            account_billing_from_capture(&route, &pool, body.usage_capture),
                        )
                    };
                    if projection_mode == UsageProjectionMode::PassThrough {
                        assert!(projection.is_none());
                        assert_eq!(usage, response["usage"]);
                        continue;
                    }
                    assert!(projection.is_some());
                    assert_eq!(
                        projection.as_ref().unwrap().prompt_cache_bounds.write_ttl,
                        Some(Duration::from_secs(300)),
                        "display TTL must not change cache state lifetime"
                    );
                    let hour = mode == Force1h
                        || (mode != Force5m && request_ttl == Some("1h"))
                        || (mode == FollowRequestDefault1h && request_ttl.is_none());
                    let key = if hour {
                        "ephemeral_1h_input_tokens"
                    } else {
                        "ephemeral_5m_input_tokens"
                    };
                    assert!(usage["cache_creation_input_tokens"].as_i64().unwrap() > 0);
                    assert_eq!(
                        usage["cache_creation"][key], usage["cache_creation_input_tokens"],
                        "{mode:?}/{request_ttl:?}/{stream}"
                    );
                    let billing = billing.unwrap();
                    assert_eq!(billing.raw_cost_usage.cache_creation_5m_input_tokens, 2000);
                    assert_eq!(billing.raw_cost_usage.cache_creation_1h_input_tokens, 0);
                }
            }
        }
    }
}

#[test]
fn prefix_tool_plus_usage_projection_shapes_account_usage() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":10,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/plus/v1/messages".to_string();
    route.prompt_cache_strategy_type = PromptCacheStrategyType::PrefixToolPlus;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    route.reported_usage = ReportedUsageConfig {
        default: ReportedUsagePathPolicy::disabled(),
    };
    let mut plus = crate::config::PrefixToolPlusCachePolicy::default();
    plus.shaping.cache_read.multiplier = 50.0;
    plus.shaping.cache_read.max_tokens = 1_000;
    plus.shaping.input.min_tokens = 5_000;
    plus.shaping.output.multiplier = 3.0;
    route.prefix_tool_plus_cache_policy = plus;
    payload_mut(&mut route).metadata = Some(Metadata {
        user_id: Some(
            "user_test_account__session_0c6b1c55-1b1e-4c4b-9d6b-3b8f2b8d9e11".to_string(),
        ),
    });
    payload_mut(&mut route).system = Some(vec![SystemMessage {
        text: "stable external plus strategy prompt ".repeat(700),
        cache_control: Some(serde_json::json!({"type": "ephemeral"})),
    }]);
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let first_projection = projection_context(&route, &pool, 0).expect("first projection");
    let first = maybe_project_non_stream_usage(body.clone(), Some(&first_projection));
    let first_reported = first.usage_capture.reported.expect("first reported usage");
    assert_eq!(first_reported.cache_read_input_tokens, 0);
    assert!(first_reported.cache_creation_input_tokens > 0);
    assert_eq!(first_reported.output_tokens, 30);
    first_projection.record_success();

    payload_mut(&mut route).messages.extend([
        Message {
            role: "assistant".to_string(),
            content: serde_json::json!("ready"),
        },
        Message {
            role: "user".to_string(),
            content: serde_json::json!("continue external plus strategy session"),
        },
    ]);
    refresh_test_route_derived_state(&mut route);
    let second_projection = projection_context(&route, &pool, 0).expect("second projection");
    let second = maybe_project_non_stream_usage(body, Some(&second_projection));
    let reported = second
        .usage_capture
        .reported
        .expect("second reported usage");
    assert_eq!(reported.cache_read_input_tokens, 1_000);
    assert!(reported.input_tokens >= 5_000);
    assert_eq!(
        reported.input_tokens
            + reported.cache_creation_input_tokens
            + reported.cache_read_input_tokens,
        reported.total_input_tokens
    );
}

#[test]
fn prefix_tool_usage_projection_applies_path_cache_creation_policy() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":0,"output_tokens":62,"cache_creation_input_tokens":1300180,"cache_read_input_tokens":37,"cache_creation":{"ephemeral_5m_input_tokens":1300180,"ephemeral_1h_input_tokens":0}}}"#,
        );
    let mut route = test_route("claude-opus-4-8");
    route.ctx.endpoint = "/claude/cc/v1/messages".to_string();
    route.prompt_cache_strategy_type = PromptCacheStrategyType::PrefixTool;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        cache_creation: ReportedUsageFieldPolicy::sample_max(4_000),
        ..ReportedUsagePathPolicy::default()
    };
    payload_mut(&mut route).metadata = Some(Metadata {
        user_id: Some(
            "user_test_account__session_57f3e60f-2cc6-4e8f-ae7e-e43753320a09".to_string(),
        ),
    });
    payload_mut(&mut route).system = Some(vec![SystemMessage {
        text: "stable account strategy prompt ".repeat(8_000),
        cache_control: Some(serde_json::json!({"type": "ephemeral"})),
    }]);
    route.request_input_tokens = count_external_route_input_tokens(payload_ref(&route));
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0).expect("projection");
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    assert_projected_cache_creation_consistent(usage);
    let reported_creation = usage["cache_creation_input_tokens"]
        .as_i64()
        .expect("reported cache creation");
    assert!(
        (1..=4_000).contains(&reported_creation),
        "reported cache creation should follow path policy, got {reported_creation}"
    );
    assert!(
        !std::str::from_utf8(&projected.body)
            .unwrap()
            .contains("1300180")
    );

    let raw = projected.usage_capture.raw.expect("raw usage");
    assert_eq!(raw.cache_creation_input_tokens, 1_300_180);
    let reported = projected.usage_capture.reported.expect("reported usage");
    assert!((1..=4_000).contains(&reported.cache_creation_input_tokens));
    assert!(projected.usage_capture.projected);
}

#[test]
fn prefix_tool_usage_projection_commits_account_cache_only_after_success() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/pool/v1/messages".to_string();
    route.prompt_cache_strategy_type = PromptCacheStrategyType::PrefixTool;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    route.reported_usage = ReportedUsageConfig {
        default: ReportedUsagePathPolicy::disabled(),
    };
    payload_mut(&mut route).metadata = Some(Metadata {
        user_id: Some(
            "user_test_account__session_8bb5523b-ec7c-4540-a9ca-beb6d79f1552".to_string(),
        ),
    });
    payload_mut(&mut route).system = Some(vec![SystemMessage {
        text: "stable account strategy prompt ".repeat(700),
        cache_control: Some(serde_json::json!({"type": "ephemeral"})),
    }]);
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let failed_projection = projection_context(&route, &pool, 0).expect("failed projection");
    let failed = maybe_project_non_stream_usage(body.clone(), Some(&failed_projection));
    let failed_value: serde_json::Value =
        serde_json::from_slice(&failed.body).expect("failed projected json");
    assert_eq!(
        failed_value["usage"]["cache_read_input_tokens"]
            .as_i64()
            .unwrap_or_default(),
        0
    );
    assert!(
        failed_value["usage"]["cache_creation_input_tokens"]
            .as_i64()
            .unwrap_or_default()
            > 0
    );

    let retry_projection = projection_context(&route, &pool, 0).expect("retry projection");
    let retry = maybe_project_non_stream_usage(body.clone(), Some(&retry_projection));
    let retry_value: serde_json::Value =
        serde_json::from_slice(&retry.body).expect("retry projected json");
    assert_eq!(
        retry_value["usage"]["cache_read_input_tokens"]
            .as_i64()
            .unwrap_or_default(),
        0
    );
    assert!(
        retry_value["usage"]["cache_creation_input_tokens"]
            .as_i64()
            .unwrap_or_default()
            > 0
    );
    retry_projection.record_success();

    payload_mut(&mut route).messages.extend([
        Message {
            role: "assistant".to_string(),
            content: serde_json::json!("ready"),
        },
        Message {
            role: "user".to_string(),
            content: serde_json::json!("continue account strategy session"),
        },
    ]);
    refresh_test_route_derived_state(&mut route);
    let second_projection = projection_context(&route, &pool, 0).expect("second projection");
    let second = maybe_project_non_stream_usage(body, Some(&second_projection));
    let second_value: serde_json::Value =
        serde_json::from_slice(&second.body).expect("second projected json");
    assert!(
        second_value["usage"]["cache_read_input_tokens"]
            .as_i64()
            .unwrap_or_default()
            > 0
    );
    let raw = second.usage_capture.raw.expect("raw usage");
    let reported = second.usage_capture.reported.expect("reported usage");
    assert_eq!(raw.input_tokens, 100000);
    assert_eq!(raw.cache_read_input_tokens, 0);
    assert!(reported.cache_read_input_tokens > 0);
    assert!(
        (32..=4_096).contains(&reported.input_tokens),
        "前缀追踪 reported input range must remain authoritative, got {}",
        reported.input_tokens
    );
    assert_eq!(
        reported.input_tokens
            + reported.cache_creation_input_tokens
            + reported.cache_read_input_tokens,
        reported.total_input_tokens
    );
}

#[test]
fn raw_passthrough_pins_cache_ttl_and_still_applies_usage_projection() {
    // Top-level cache_control (automatic caching) over a prefix above the minimum.
    let raw = serde_json::json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 8,
        "messages": [{"role": "user", "content": "hello"}],
        "system": [{"type": "text", "text": "You are a careful coding assistant. ".repeat(200)}],
        "cache_control": {"type": "ephemeral"},
        "stream": false,
        "metadata": {"user_id": "raw-projection-session"}
    })
    .to_string();
    let raw = raw.as_bytes();
    let route = raw_test_route(raw);
    assert!(
        crate::platform::claude::request_cache::test_support::payload(&route.ctx.facts).is_none()
    );
    assert_eq!(route.request_input_tokens, 0);

    let mut pool = test_pool("http://pool.example.com", false);

    pool.model_mapping_mode = ModelMappingMode::Passthrough;
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let prepared = account_prepare_request(&route, &pool).unwrap();
    let mut expected: serde_json::Value = serde_json::from_slice(raw).unwrap();
    expected["cache_control"]["ttl"] = json!("5m");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&prepared.body).unwrap(),
        expected
    );
    assert_eq!(route.effective_raw_body, Bytes::copy_from_slice(raw));

    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":5,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let projection = projection_context(&route, &pool, 0).expect("raw usage projection");
    assert!(projection.raw_input_tokens > 0);

    let projected = maybe_project_non_stream_usage(body.clone(), Some(&projection));
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert!(projected.usage_capture.projected);
    assert_eq!(
        projected.usage_capture.request_input_tokens,
        Some(projection.raw_input_tokens)
    );
    assert_ne!(projected.body, body);
    assert!(
        usage
            .get("input_tokens")
            .and_then(|value| value.as_i64())
            .is_some_and(|tokens| (1..=96).contains(&tokens))
    );
}

#[test]
fn sse_event_passthrough_keeps_nested_usage_when_projection_disabled() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":0,"output_tokens":62,"cache_creation_input_tokens":1300180,"cache_read_input_tokens":37,"cache_creation":{"ephemeral_5m_input_tokens":1300180,"ephemeral_1h_input_tokens":0}}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        stream_response_mode: Some(StreamResponseMode::EventPassthrough),
        ..ExternalUsageCapture::default()
    }));

    let passthrough = process_sse_event_with_plan(
        event,
        None,
        Some(&capture),
        None,
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );

    assert_eq!(passthrough, event);
    let capture = capture.lock().clone();
    assert!(!capture.projected);
    let raw = capture.raw.expect("raw usage");
    assert_eq!(raw.cache_creation_input_tokens, 1_300_180);
    assert_eq!(raw.cache_creation_5m_input_tokens, 1_300_180);
}

#[test]
fn sse_event_passthrough_keeps_usage_body_when_projection_disabled() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        stream_response_mode: Some(StreamResponseMode::EventPassthrough),
        ..ExternalUsageCapture::default()
    }));

    let passthrough = process_sse_event_with_plan(
        event,
        None,
        Some(&capture),
        None,
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );

    assert_eq!(passthrough, event);
    let capture = capture.lock().clone();
    assert!(!capture.projected);
    assert_eq!(capture.raw.expect("raw").input_tokens, 100000);
    assert_eq!(capture.reported.expect("reported").input_tokens, 100000);
}

#[test]
fn sse_event_passthrough_rewrites_message_start_usage_when_projection_enabled() {
    let event = br#"event: message_start
data: {"type":"message_start","message":{"id":"msg_fake","type":"message","role":"assistant","content":[],"model":"fake-sonnet","stop_reason":null,"usage":{"input_tokens":100000,"output_tokens":0,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        stream_response_mode: Some(StreamResponseMode::EventPassthrough),
        ..ExternalUsageCapture::default()
    }));
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");

    let passthrough = process_sse_event_with_plan(
        event,
        Some(&projection),
        Some(&capture),
        None,
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );

    assert_ne!(passthrough, event);
    let text = std::str::from_utf8(&passthrough).expect("rewritten utf8");
    assert!(!text.contains(r#""input_tokens":100000"#));
    let capture = capture.lock().clone();
    assert!(capture.projected);
    assert_eq!(capture.raw.expect("raw").input_tokens, 100000);
    let reported = capture.reported.expect("reported usage");
    assert!((1..=96).contains(&reported.input_tokens));
    assert_eq!(reported.output_tokens, 0);
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn sse_event_passthrough_rewrites_usage_when_projection_enabled() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        stream_response_mode: Some(StreamResponseMode::EventPassthrough),
        ..ExternalUsageCapture::default()
    }));
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");

    let passthrough = process_sse_event_with_plan(
        event,
        Some(&projection),
        Some(&capture),
        None,
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );

    assert_ne!(passthrough, event);
    let text = std::str::from_utf8(&passthrough).expect("rewritten utf8");
    assert!(!text.contains(r#""input_tokens":100000"#));
    let capture = capture.lock().clone();
    assert!(capture.projected);
    assert_eq!(
        capture.stream_response_mode,
        Some(StreamResponseMode::EventPassthrough)
    );
    assert_eq!(capture.raw.expect("raw").input_tokens, 100000);
    let reported = capture.reported.expect("reported usage");
    assert!((1..=96).contains(&reported.input_tokens));
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert!(reported.cache_creation_input_tokens > 0);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn sse_message_start_usage_is_rewritten_without_committing_cache_state() {
    let event = br#"event: message_start
data: {"type":"message_start","message":{"id":"msg_fake","type":"message","role":"assistant","content":[],"model":"fake-sonnet","stop_reason":null,"usage":{"input_tokens":100000,"output_tokens":0,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}}

"#;
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let projected = rewrite_sse_event_usage(event, Some(&projection), None);
    let text = std::str::from_utf8(&projected).expect("projected utf8");

    assert!(text.contains(r#""type":"message_start""#));
    assert!(!text.contains(r#""input_tokens":100000"#));
    assert!(text.contains(r#""cache_read_input_tokens":0"#));
    assert!(text.contains(r#""output_tokens":0"#));

    let mut second_route = route.clone();
    payload_mut(&mut second_route).messages.extend([
        Message {
            role: "assistant".to_string(),
            content: serde_json::json!("ready"),
        },
        Message {
            role: "user".to_string(),
            content: serde_json::json!("continue after start event only"),
        },
    ]);
    let second_projection = projection_context(&second_route, &pool, 0).expect("second projection");
    let mut final_usage = serde_json::json!({
        "input_tokens": 100000,
        "output_tokens": 1,
        "cache_creation_input_tokens": 50000,
        "cache_read_input_tokens": 0
    });
    let final_projected =
        project_usage_value(&mut final_usage, Some(&second_projection), true, None)
            .expect("final projected usage");
    assert_eq!(final_projected.reported.cache_read_input_tokens, 0);
}

#[test]
fn sse_usage_projection_applies_output_uplift_to_reported_usage() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":1200,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/claude/v1/messages".to_string();
    route.reported_usage = ReportedUsageConfig::default();
    disable_path_output_postprocess(&mut route);
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_output_uplift(&route, &pool, 0, false, 10, 1_000, 50)
        .expect("projection");
    let projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let text = std::str::from_utf8(&projected).expect("projected sse");
    assert!(text.contains(r#""output_tokens":1800"#));

    let capture = capture.lock().clone();
    let shaped = capture.shaped.expect("shaped usage");
    let reported = capture.reported.expect("reported usage");
    assert_eq!(shaped.output_tokens, 1200);
    assert_eq!(reported.output_tokens, uplift_tokens(1200, 50));
}

#[test]
fn sse_usage_projection_captures_raw_and_reported_usage() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let _projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let capture = capture.lock().clone();
    let raw = capture.raw.expect("raw usage");
    let reported = capture.reported.expect("reported usage");

    assert_eq!(raw.input_tokens, 100000);
    assert!((1..=96).contains(&reported.input_tokens));
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert!(reported.cache_creation_input_tokens > 0);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn sse_usage_projection_cost_floor_repairs_final_stream_usage() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut route = test_route("claude-sonnet-4-5");
    let input_cap = 96;
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(input_cap),
            cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(3_000, 1.2),
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_cost_floor(&route, &pool, 0).expect("projection");

    let projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let text = std::str::from_utf8(&projected).expect("projected sse");
    let billing =
        account_billing_from_capture_ref(&route, &pool, &capture).expect("stream billing");

    assert!(billing.pricing_available);
    assert!(billing.reported_cost_usd + 0.000000001 >= billing.raw_cost_usd * 1.10);
    assert_eq!(
        event_usage_i64(text, "input_tokens"),
        i64::from(billing.reported_usage.input_tokens)
    );
    assert!(
        billing.reported_usage.input_tokens <= input_cap,
        "final stream input should still respect the configured path input policy"
    );
    assert_eq!(
        billing.reported_usage.total_input_tokens,
        billing
            .reported_usage
            .input_tokens
            .saturating_add(billing.reported_usage.cache_read_input_tokens)
            .saturating_add(billing.reported_usage.cache_creation_input_tokens)
    );
}

#[test]
fn sse_usage_projection_cost_floor_repairs_zero_output_after_stream_text() {
    let text_event = br#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello world from stream"}}

"#;
    let usage_event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":1,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut route = test_route("claude-sonnet-4-5");
    let input_cap = 96;
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(input_cap),
            cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(3_000, 1.2),
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_cost_floor(&route, &pool, 0).expect("projection");
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);

    let text_out =
        process_sse_event_with_plan(text_event, Some(&projection), Some(&capture), None, plan);
    assert_eq!(text_out, text_event);

    let projected =
        process_sse_event_with_plan(usage_event, Some(&projection), Some(&capture), None, plan);
    let text = std::str::from_utf8(&projected).expect("projected sse");
    let billing =
        account_billing_from_capture_ref(&route, &pool, &capture).expect("stream billing");

    assert_eq!(billing.raw_usage.input_tokens, 1);
    assert_eq!(billing.raw_usage.output_tokens, 0);
    assert!(
        billing.reported_usage.total_input_tokens > billing.raw_usage.total_input_tokens,
        "tiny stream usage should still be repaired even when input sampling keeps input small"
    );
    assert!(
        billing.reported_usage.input_tokens <= input_cap,
        "tiny stream repair should still respect the configured path input policy"
    );
    assert!(billing.reported_usage.output_tokens > 0);
    assert!(billing.reported_cost_usd > billing.raw_cost_usd);
    assert!(event_usage_i64(text, "output_tokens") > 0);
}

#[test]
fn sse_usage_projection_handles_nested_only_cache_creation_split() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":0,"output_tokens":62,"cache_creation_input_tokens":0,"cache_read_input_tokens":37,"cache_creation":{"ephemeral_5m_input_tokens":1300180,"ephemeral_1h_input_tokens":0}}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let route = test_route("claude-opus-4-8");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");

    let projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let text = std::str::from_utf8(&projected).expect("projected utf8");
    assert!(!text.contains("1300180"));
    assert_ne!(projected, event);

    let value = event_data_value(&projected);
    assert_projected_cache_creation_consistent(&value["usage"]);

    let capture = capture.lock().clone();
    let raw = capture.raw.expect("raw usage");
    assert_eq!(raw.cache_creation_input_tokens, 1_300_180);
    assert_eq!(raw.cache_creation_5m_input_tokens, 1_300_180);
}

#[test]
fn sse_usage_projection_preserves_delimiters_and_done_events() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

data: [DONE]

"#;
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0);
    let projected = rewrite_sse_event_usage(event, projection.as_ref(), None);
    let text = String::from_utf8(projected).expect("utf8");

    assert!(text.contains("data: [DONE]"));
    assert!(text.contains("\n\n"));
    assert!(!text.contains(r#""input_tokens":100000"#));
}

#[test]
fn sse_usage_projection_repairs_raw_output_from_stream_text_estimate_without_cost_floor() {
    let text_event = br#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello world from stream"}}

"#;
    let usage_event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":1,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_strategy_type = PromptCacheStrategyType::NoCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);

    let text_out =
        process_sse_event_with_plan(text_event, Some(&projection), Some(&capture), None, plan);
    assert_eq!(text_out, text_event);

    let projected =
        process_sse_event_with_plan(usage_event, Some(&projection), Some(&capture), None, plan);
    let text = std::str::from_utf8(&projected).expect("projected sse");
    let billing =
        account_billing_from_capture_ref(&route, &pool, &capture).expect("stream billing");

    assert_eq!(billing.raw_usage.output_tokens, 0);
    assert!(capture.lock().estimated_output_tokens > 0);
    assert_eq!(
        billing.reported_usage.output_tokens,
        capture.lock().estimated_output_tokens
    );
    assert_eq!(
        event_usage_i64(text, "output_tokens"),
        i64::from(billing.reported_usage.output_tokens)
    );
}

#[test]
fn sse_usage_projection_rewrites_nested_1h_cache_creation_split() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":0,"output_tokens":135,"cache_creation_input_tokens":1998336,"cache_read_input_tokens":17,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":1998336}}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut route = test_route("claude-opus-4-8");
    payload_mut(&mut route).stream = true;
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");

    let projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let text = std::str::from_utf8(&projected).expect("projected utf8");
    assert!(!text.contains("1998336"));

    let value = event_data_value(&projected);
    let usage = &value["usage"];
    assert_projected_cache_creation_consistent(usage);
    assert!(
        usage["cache_creation_input_tokens"]
            .as_i64()
            .expect("projected aggregate")
            < 1_998_336
    );
    assert_eq!(
        usage["cache_creation"]["ephemeral_1h_input_tokens"]
            .as_i64()
            .expect("projected 1h cache creation"),
        0,
        "external upstream 1h must not leak when the request did not ask for ttl=1h"
    );
    assert_eq!(
        usage["cache_creation"]["ephemeral_5m_input_tokens"]
            .as_i64()
            .expect("projected 5m cache creation"),
        usage["cache_creation_input_tokens"]
            .as_i64()
            .expect("projected aggregate"),
        "default projected cache creation should stay in the 5m bucket"
    );

    let capture = capture.lock().clone();
    let raw = capture.raw.expect("raw usage");
    assert_eq!(raw.cache_creation_input_tokens, 1_998_336);
    assert_eq!(raw.cache_creation_5m_input_tokens, 0);
    assert_eq!(raw.cache_creation_1h_input_tokens, 1_998_336);
}

#[test]
fn sse_usage_projection_rewrites_nested_5m_cache_creation_split() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":0,"output_tokens":62,"cache_creation_input_tokens":1300180,"cache_read_input_tokens":37,"cache_creation":{"ephemeral_5m_input_tokens":1300180,"ephemeral_1h_input_tokens":0}}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let route = test_route("claude-opus-4-8");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");

    let projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let text = std::str::from_utf8(&projected).expect("projected utf8");
    assert!(!text.contains("1300180"));

    let value = event_data_value(&projected);
    let usage = &value["usage"];
    assert_projected_cache_creation_consistent(usage);
    assert!(
        usage["cache_creation_input_tokens"]
            .as_i64()
            .expect("projected aggregate")
            < 1_300_180
    );

    let capture = capture.lock().clone();
    let raw = capture.raw.expect("raw usage");
    assert_eq!(raw.cache_creation_input_tokens, 1_300_180);
    assert_eq!(raw.cache_creation_5m_input_tokens, 1_300_180);
    assert_eq!(raw.cache_creation_1h_input_tokens, 0);
    let reported = capture.reported.expect("reported usage");
    assert_eq!(
        reported.cache_creation_input_tokens,
        usage["cache_creation_input_tokens"].as_i64().unwrap() as i32
    );
}

#[test]
fn sse_usage_projection_shapes_uncached_stream_usage_by_path_policy() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":4165,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}

"#;
    let mut route = test_route("claude-opus-4-6");
    payload_mut(&mut route).stream = true;
    route.request_input_tokens = 4165;
    route.prompt_cache_target_read_ratio = 0.5;
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));

    let projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));

    assert_ne!(projected, event);
    let value = event_data_value(&projected);
    let usage = &value["usage"];
    assert_eq!(usage["input_tokens"].as_i64().expect("projected input"), 1);
    assert_eq!(
        usage["output_tokens"].as_i64().expect("projected output"),
        2
    );
    assert_eq!(
        usage["cache_read_input_tokens"]
            .as_i64()
            .expect("projected cache read"),
        0
    );
    assert_eq!(
        usage["cache_creation_input_tokens"]
            .as_i64()
            .expect("projected cache creation"),
        4164
    );
    assert_projected_cache_creation_consistent(usage);
    let capture = capture.lock().clone();
    assert!(capture.projected);
    assert_eq!(capture.raw.map(|usage| usage.input_tokens), Some(4165));
    let reported = capture.reported.expect("reported usage");
    assert_eq!(reported.input_tokens, 1);
    assert_eq!(reported.cache_creation_input_tokens, 4164);
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn sse_usage_projection_uses_request_ttl_for_1h_cache_creation_split() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":0,"output_tokens":135,"cache_creation_input_tokens":1300180,"cache_read_input_tokens":17,"cache_creation":{"ephemeral_5m_input_tokens":1300180,"ephemeral_1h_input_tokens":0}}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mut route = test_route("claude-opus-4-8");
    payload_mut(&mut route).stream = true;
    payload_mut(&mut route).system = Some(vec![SystemMessage {
        text: "stable external ttl one hour prompt ".repeat(8_000),
        cache_control: Some(serde_json::json!({"type": "ephemeral", "ttl": "1h"})),
    }]);
    route.request_input_tokens = count_external_route_input_tokens(payload_ref(&route));
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");

    let projected = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let text = std::str::from_utf8(&projected).expect("projected utf8");
    assert!(!text.contains("1300180"));

    let value = event_data_value(&projected);
    let usage = &value["usage"];
    assert_projected_cache_creation_consistent(usage);
    let aggregate = usage["cache_creation_input_tokens"]
        .as_i64()
        .expect("projected aggregate");
    assert!(aggregate > 0);
    assert!(
        aggregate < 1_300_180,
        "projected cache creation should follow the local path policy"
    );
    assert_eq!(
        usage["cache_creation"]["ephemeral_1h_input_tokens"]
            .as_i64()
            .expect("projected 1h cache creation"),
        aggregate,
        "explicit request ttl=1h should put projected creation in the 1h bucket"
    );
    assert_eq!(
        usage["cache_creation"]["ephemeral_5m_input_tokens"]
            .as_i64()
            .expect("projected 5m cache creation"),
        0
    );

    let capture = capture.lock().clone();
    let raw = capture.raw.expect("raw usage");
    assert_eq!(raw.cache_creation_input_tokens, 1_300_180);
    assert_eq!(raw.cache_creation_5m_input_tokens, 1_300_180);
    assert_eq!(raw.cache_creation_1h_input_tokens, 0);
    let reported = capture.reported.expect("reported usage");
    assert_eq!(reported.cache_creation_input_tokens as i64, aggregate);
    assert_eq!(reported.cache_creation_1h_input_tokens as i64, aggregate);
    assert_eq!(reported.cache_creation_5m_input_tokens, 0);
    assert!(capture.projected);
}

#[test]
fn usage_projection_applies_current_path_policy_to_json_body() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let projected = maybe_project_non_stream_usage(body.clone(), Some(&projection));

    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    assert!(
        usage
            .get("input_tokens")
            .and_then(|value| value.as_i64())
            .is_some_and(|tokens| (1..=96).contains(&tokens))
    );
    assert!(
        usage
            .get("cache_read_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default()
            == 0
    );
    assert!(
        usage
            .get("cache_creation_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default()
            > 0
    );
    let reported = projected.usage_capture.reported.expect("reported usage");
    assert!((1..=96).contains(&reported.input_tokens));
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_applies_account_uplift_after_path_policy() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/claude/v1/messages".to_string();
    route.reported_usage = ReportedUsageConfig::default();
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let no_uplift_projection = projection_context(&route, &pool, 0).expect("projection");
    let no_uplift = maybe_project_non_stream_usage(body.clone(), Some(&no_uplift_projection));
    let with_uplift_projection = projection_context(&route, &pool, 25).expect("projection");
    let with_uplift = maybe_project_non_stream_usage(body, Some(&with_uplift_projection));

    let no_uplift_usage = no_uplift.usage_capture.reported.expect("no uplift usage");
    let with_uplift_shaped = with_uplift
        .usage_capture
        .shaped
        .expect("with uplift shaped usage");
    let with_uplift_usage = with_uplift.usage_capture.reported.expect("uplift usage");
    assert_eq!(
        with_uplift_shaped.total_input_tokens,
        no_uplift_usage.total_input_tokens
    );
    assert_eq!(
        with_uplift_shaped.input_tokens,
        no_uplift_usage.input_tokens
    );
    assert_eq!(
        with_uplift_shaped.output_tokens,
        no_uplift_usage.output_tokens
    );
    assert_eq!(
        with_uplift_shaped.cache_creation_input_tokens,
        no_uplift_usage.cache_creation_input_tokens
    );
    assert_eq!(
        with_uplift_shaped.cache_read_input_tokens,
        no_uplift_usage.cache_read_input_tokens
    );
    assert_eq!(with_uplift_usage.input_tokens, no_uplift_usage.input_tokens);
    assert_eq!(
        with_uplift_usage.cache_creation_input_tokens,
        uplift_tokens(no_uplift_usage.cache_creation_input_tokens, 25)
    );
    assert_eq!(
        with_uplift_usage.cache_read_input_tokens,
        uplift_tokens(no_uplift_usage.cache_read_input_tokens, 25)
    );
}

#[test]
fn usage_projection_carries_cache_read_evidence_across_split_sse_events() {
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let start = br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":100000,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":120000}}}

"#;
    let delta = br#"event: message_delta
data: {"type":"message_delta","usage":{"output_tokens":2}}

"#;

    let _ = rewrite_sse_event_usage(start, Some(&projection), Some(&capture));
    let final_event = rewrite_sse_event_usage(delta, Some(&projection), Some(&capture));
    let final_value = event_data_value(&final_event);
    let final_usage = &final_value["usage"];
    let reported = capture.lock().reported.expect("reported usage");

    assert!((1..=96).contains(&reported.input_tokens));
    assert_eq!(reported.input_tokens as i64, final_usage["input_tokens"]);
    assert_eq!(reported.output_tokens, 2);
    assert!(reported.cache_read_input_tokens > 0);
    assert_ne!(reported.cache_read_input_tokens, 120_000);
    assert_eq!(
        reported.cache_read_input_tokens as i64,
        final_usage["cache_read_input_tokens"]
    );
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_cost_floor_keeps_no_cache_route_cache_free() {
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_strategy_type = PromptCacheStrategyType::NoCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(64),
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_cost_floor(&route, &pool, 0).expect("projection");

    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":25000,"cache_creation":{"ephemeral_5m_input_tokens":50000,"ephemeral_1h_input_tokens":0}}}"#,
        );
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert!(billing.pricing_available);
    assert!(
        billing.reported_cost_usd < billing.raw_cost_usd,
        "no-cache routes must not turn upstream cache cost into local cache or input hard-top"
    );
    assert_eq!(usage["cache_creation_input_tokens"].as_i64(), Some(0));
    assert_eq!(usage["cache_read_input_tokens"].as_i64(), Some(0));
    assert!(usage.get("cache_creation").is_none());
    assert_eq!(billing.reported_usage.cache_creation_input_tokens, 0);
    assert_eq!(billing.reported_usage.cache_read_input_tokens, 0);
    assert_eq!(
        billing.reported_usage.input_tokens,
        count_external_route_input_tokens(payload_ref(&route))
    );
}

#[test]
fn usage_projection_cost_floor_keeps_path_shaped_usage_when_cost_already_covers_raw() {
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::raw(),
            output: ReportedUsageFieldPolicy::raw(),
            cache_read: ReportedUsageFieldPolicy::preserve(),
            cache_creation: ReportedUsageFieldPolicy::preserve(),
            output_uplift_min_tokens: 1,
            output_uplift_percent: 50,
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let baseline_projection =
        projection_context_with_output_uplift(&route, &pool, 0, false, 10, 1, 50)
            .expect("baseline");
    let projection = projection_context_with_output_uplift(&route, &pool, 0, true, 10, 1, 50)
        .expect("projection");

    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":40,"output_tokens":1000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let baseline = maybe_project_non_stream_usage(body.clone(), Some(&baseline_projection));
    let baseline_billing = account_billing_from_capture(&route, &pool, baseline.usage_capture)
        .expect("baseline billing");
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");

    assert!(baseline_billing.reported_cost_usd >= baseline_billing.raw_cost_usd * 1.10);
    assert_eq!(billing.reported_usage, baseline_billing.reported_usage);
    assert!((billing.reported_cost_usd - baseline_billing.reported_cost_usd).abs() < 0.000000001);
    assert_eq!(projected.body, baseline.body);
}

#[test]
fn usage_projection_cost_floor_margin_percent_sets_target_cost() {
    let body = Bytes::from_static(
        br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":50000,"ephemeral_1h_input_tokens":0}}}"#,
    );
    let mut route = test_route("claude-sonnet-4-5");
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(96),
            cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(3_000, 1.2),
            final_cache_creation_max_tokens: 200_000,
            final_cache_creation_jitter_min_tokens: 0,
            final_cache_creation_jitter_max_tokens: 0,
            final_cache_read_max_tokens: 200_000,
            final_cache_read_jitter_min_tokens: 0,
            final_cache_read_jitter_max_tokens: 0,
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection =
        projection_context_with_cost_floor_margin(&route, &pool, 0, 25).expect("projection");

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");

    assert!(billing.pricing_available);
    assert!(
        billing.reported_cost_usd + 0.000000001 >= billing.raw_cost_usd * 1.25,
        "reported cost {} should cover raw cost {} with configured margin",
        billing.reported_cost_usd,
        billing.raw_cost_usd
    );
    assert!(
        billing.reported_usage.cache_creation_input_tokens
            > billing.shaped_usage.cache_creation_input_tokens
    );
}

#[test]
fn usage_projection_cost_floor_repairs_cache_write_before_cache_read_and_respects_caps() {
    let body = Bytes::from_static(
        br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":1000000,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":750000,"ephemeral_1h_input_tokens":250000}}}"#,
    );
    let mut route = test_route("claude-sonnet-4-5");
    let input_cap = 96;
    let cache_creation_cap = 1_000;
    let cache_read_cap = 2_000;
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(input_cap),
            cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(10, 1.0),
            final_cache_creation_max_tokens: cache_creation_cap,
            final_cache_creation_jitter_min_tokens: 0,
            final_cache_creation_jitter_max_tokens: 0,
            final_cache_read_max_tokens: cache_read_cap,
            final_cache_read_jitter_min_tokens: 0,
            final_cache_read_jitter_max_tokens: 0,
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_cost_floor(&route, &pool, 0).expect("projection");

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert!(billing.pricing_available);
    assert!(billing.reported_cost_usd < billing.raw_cost_usd);
    assert!(billing.reported_usage.input_tokens <= input_cap);
    assert_eq!(
        billing.reported_usage.cache_creation_input_tokens,
        cache_creation_cap
    );
    assert_eq!(
        billing.reported_usage.cache_read_input_tokens,
        cache_read_cap
    );
    assert_eq!(
        billing.reported_usage.total_input_tokens,
        billing
            .reported_usage
            .input_tokens
            .saturating_add(cache_creation_cap)
            .saturating_add(cache_read_cap)
    );
    assert_eq!(
        usage["cache_creation_input_tokens"].as_i64(),
        Some(i64::from(cache_creation_cap))
    );
    assert_eq!(
        usage["cache_read_input_tokens"].as_i64(),
        Some(i64::from(cache_read_cap))
    );
    assert_projected_cache_creation_consistent(usage);
}

#[test]
fn usage_projection_cost_floor_repairs_reported_usage_before_billing() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    let input_cap = 96;
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(input_cap),
            cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(3_000, 1.2),
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_cost_floor(&route, &pool, 0).expect("projection");

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert!(billing.pricing_available);
    assert!(billing.shaped_cost_usd < billing.raw_cost_usd);
    assert!(
        billing.reported_cost_usd + 0.000000001 >= billing.raw_cost_usd * 1.10,
        "reported cost {} should cover raw cost {} plus margin",
        billing.reported_cost_usd,
        billing.raw_cost_usd
    );
    assert!(
        billing.reported_usage.cache_creation_input_tokens
            > billing.shaped_usage.cache_creation_input_tokens,
        "cache write evidence should be repaired through cache_creation first"
    );
    assert_eq!(
        usage["input_tokens"].as_i64().expect("final input"),
        i64::from(billing.reported_usage.input_tokens)
    );
    assert!(
        billing.reported_usage.input_tokens <= input_cap,
        "cost floor should not bypass the configured path input policy"
    );
    assert_eq!(
        billing.reported_usage.total_input_tokens,
        billing
            .reported_usage
            .input_tokens
            .saturating_add(billing.reported_usage.cache_read_input_tokens)
            .saturating_add(billing.reported_usage.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_cost_floor_repairs_suspicious_tiny_raw_usage() {
    let body = Bytes::from_static(
            br#"{"type":"message","content":[{"type":"text","text":"hello world from response"}],"usage":{"input_tokens":1,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let route = test_route("claude-sonnet-4-5");
    assert!(route.request_input_tokens >= 512);
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context_with_cost_floor(&route, &pool, 0).expect("projection");

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert_eq!(billing.raw_usage.input_tokens, 1);
    assert_eq!(billing.raw_usage.output_tokens, 0);
    // 可疑的 1 token 上游 usage 按请求估算修复：修复后的总输入（input + 缓存）与计费都
    // 远大于原始值。下发的 input 字段本身仍按 reportedUsage.input 采样，可能恰好为 1，
    // 所以这里断言总量而不是单个 input 字段。
    assert!(
        billing.reported_usage.total_input_tokens > 1,
        "{:?}",
        billing.reported_usage
    );
    assert!(billing.reported_usage.output_tokens > 0);
    let downstream_total = [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .iter()
    .map(|key| usage[*key].as_i64().unwrap_or_default())
    .sum::<i64>();
    assert!(downstream_total > 1, "{usage}");
    assert!(usage["output_tokens"].as_i64().expect("output") > 0);
    assert!(billing.reported_cost_usd > billing.raw_cost_usd);
}

#[test]
fn usage_projection_disabled_reported_usage_blocks_non_stream_projection() {
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        enabled: false,
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0);
    assert!(projection.is_none());
}

#[test]
fn usage_projection_disabled_reported_usage_blocks_stream_projection() {
    let mut route = test_route("claude-sonnet-4-5");
    payload_mut(&mut route).stream = true;
    route.reported_usage.default = ReportedUsagePathPolicy {
        enabled: false,
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0);
    assert!(projection.is_none());
}

#[test]
fn usage_projection_does_not_force_cache_for_small_current_path_request() {
    let mut route = test_route("claude-opus-4-7");
    route.request_input_tokens = 1;
    route.prompt_cache_strategy_type = PromptCacheStrategyType::CurrentHighCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::HighCache;
    route.prompt_cache_scale_min_input_tokens = 20_000;
    configure_usage_projection_test_path(
        &mut route,
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(600),
            cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(150_000, 1.5),
            ..ReportedUsagePathPolicy::default()
        },
    );
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":4,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
    );

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert_eq!(billing.raw_usage.input_tokens, 4);
    assert_eq!(billing.raw_usage.cache_read_input_tokens, 0);
    assert_eq!(billing.raw_usage.cache_creation_input_tokens, 0);
    assert_eq!(billing.reported_usage.cache_read_input_tokens, 0);
    assert_eq!(billing.reported_usage.cache_creation_input_tokens, 0);
    assert_eq!(usage["cache_read_input_tokens"].as_i64(), Some(0));
    assert_eq!(usage["cache_creation_input_tokens"].as_i64(), Some(0));
}

#[test]
fn usage_projection_does_not_leak_uncommitted_read_evidence_to_next_request() {
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let first_projection = projection_context(&route, &pool, 0).expect("first projection");
    let first = maybe_project_non_stream_usage(
        Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":120000}}"#,
        ),
        Some(&first_projection),
    );
    assert!(
        first
            .usage_capture
            .reported
            .expect("first reported usage")
            .cache_read_input_tokens
            > 0
    );

    let next_projection = projection_context(&route, &pool, 0).expect("next projection");
    let next = maybe_project_non_stream_usage(
        Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        ),
        Some(&next_projection),
    );
    let next_reported = next.usage_capture.reported.expect("next reported usage");

    assert!((1..=96).contains(&next_reported.input_tokens));
    assert_eq!(next_reported.cache_read_input_tokens, 0);
    assert_eq!(
        next_reported.total_input_tokens,
        next_reported
            .input_tokens
            .saturating_add(next_reported.cache_read_input_tokens)
            .saturating_add(next_reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_final_cache_creation_guard_runs_after_account_uplift() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.request_input_tokens = 200_000;
    route.reported_usage.default = ReportedUsagePathPolicy {
        final_cache_creation_max_tokens: 100,
        final_cache_creation_jitter_min_tokens: 0,
        final_cache_creation_jitter_max_tokens: 0,
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 200).expect("projection");
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    let reported = projected.usage_capture.reported.expect("reported usage");

    assert_eq!(reported.input_tokens, 1);
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert_eq!(reported.cache_creation_input_tokens, 100);
    assert_eq!(
        usage
            .get("cache_creation_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        100
    );
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_final_cache_read_guard_runs_after_account_uplift() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        final_cache_read_max_tokens: 100,
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let warmup_projection = projection_context(&route, &pool, 0).expect("warmup projection");
    let _warmup = maybe_project_non_stream_usage(body.clone(), Some(&warmup_projection));
    warmup_projection.record_success();

    payload_mut(&mut route).messages.extend([
        Message {
            role: "assistant".to_string(),
            content: serde_json::json!("ready"),
        },
        Message {
            role: "user".to_string(),
            content: serde_json::json!("continue external projection session"),
        },
    ]);
    refresh_test_route_derived_state(&mut route);
    let projection = projection_context(&route, &pool, 200).expect("projection");
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let reported = projected.usage_capture.reported.expect("reported usage");

    assert_eq!(reported.cache_read_input_tokens, 100);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_final_input_guard_leaves_compliant_input_unchanged() {
    let policy = ReportedCacheUsagePolicy::from_path_policy(
        ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::sample_input_max(96),
            ..ReportedUsagePathPolicy::default()
        },
        42,
    )
    .expect("policy");
    let usage = CacheUsage {
        total_input_tokens: 50_000,
        input_tokens: 42,
        output_tokens: 1,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 49_958,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    };

    let guarded = policy.apply_final_input_guard(usage);

    assert_eq!(guarded.input_tokens, 42);
    assert_eq!(guarded.cache_read_input_tokens, 49_958);
    assert_eq!(guarded.total_input_tokens, 50_000);
}

#[test]
fn usage_projection_final_input_guard_samples_input_without_cache_read_after_uplift() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 200).expect("projection");
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let reported = projected.usage_capture.reported.expect("reported usage");

    assert!((1..=96).contains(&reported.input_tokens));
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert!(reported.cache_creation_input_tokens > 0);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_final_output_guard_caps_after_external_output_uplift() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":4165,"output_tokens":80,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-opus-4-6");
    route.request_input_tokens = 4165;
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        final_output_max_tokens: 80,
        final_output_jitter_min_tokens: 10,
        final_output_jitter_max_tokens: 10,
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context_with_output_uplift(&route, &pool, 0, false, 10, 1, 100)
        .expect("projection");
    let projected = maybe_project_non_stream_usage(body.clone(), Some(&projection));

    assert_ne!(projected.body, body);
    assert!(projected.usage_capture.projected);
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    assert_eq!(usage["output_tokens"].as_i64().unwrap(), 70);
    let reported = projected.usage_capture.reported.expect("reported usage");
    assert_eq!(reported.output_tokens, 70);
}

#[test]
fn usage_projection_ignores_external_cache_when_local_policy_has_no_cache() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":7,"cache_creation_input_tokens":50000,"cache_read_input_tokens":25000}}"#,
        );
    let mut route = test_route("claude-sonnet-4-6");
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 25).expect("projection");
    let projected = maybe_project_non_stream_usage(body.clone(), Some(&projection));

    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    assert_eq!(
        usage
            .get("input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        count_external_route_input_tokens(payload_ref(&route)) as i64
    );
    assert_eq!(
        usage
            .get("cache_creation_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        0
    );
    assert_eq!(
        usage
            .get("cache_read_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        0
    );
    assert!(projected.usage_capture.projected);
    assert_eq!(
        projected
            .usage_capture
            .raw
            .expect("raw")
            .cache_creation_input_tokens,
        50_000
    );
    assert_eq!(
        projected
            .usage_capture
            .reported
            .expect("reported")
            .input_tokens,
        count_external_route_input_tokens(payload_ref(&route))
    );
    assert_eq!(
        projected
            .usage_capture
            .reported
            .expect("reported")
            .cache_creation_input_tokens,
        0
    );
}

#[test]
fn usage_projection_ignores_external_raw_cache_when_local_policy_reads() {
    let raw_creation_body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":80000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/claude/v1/messages".to_string();
    route.reported_usage = ReportedUsageConfig::default();
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let first_projection = projection_context(&route, &pool, 0).expect("first projection");
    let first = maybe_project_non_stream_usage(raw_creation_body.clone(), Some(&first_projection));
    let first_value: serde_json::Value =
        serde_json::from_slice(&first.body).expect("first projected json");
    let first_usage = first_value.get("usage").expect("first usage");
    assert!(
        first_usage
            .get("cache_creation_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default()
            > 0
    );
    first_projection.record_success();

    payload_mut(&mut route).messages.extend([
        Message {
            role: "assistant".to_string(),
            content: serde_json::json!("ready"),
        },
        Message {
            role: "user".to_string(),
            content: serde_json::json!("continue external projection session"),
        },
    ]);
    refresh_test_route_derived_state(&mut route);
    let second_projection = projection_context(&route, &pool, 0).expect("second projection");
    let second = maybe_project_non_stream_usage(raw_creation_body, Some(&second_projection));
    let second_value: serde_json::Value =
        serde_json::from_slice(&second.body).expect("second projected json");
    let second_usage = second_value.get("usage").expect("second usage");
    let second_creation = second_usage
        .get("cache_creation_input_tokens")
        .and_then(|value| value.as_i64())
        .unwrap_or_default();
    let second_read = second_usage
        .get("cache_read_input_tokens")
        .and_then(|value| value.as_i64())
        .unwrap_or_default();

    assert_eq!(second_creation, 0);
    assert!(second_read > 0);
    assert_ne!(second_creation, 80_000);
}

#[test]
fn usage_projection_no_cache_route_removes_external_cache_usage() {
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_strategy_type = PromptCacheStrategyType::NoCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(64),
        output: ReportedUsageFieldPolicy::sample_max(5),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0);
    assert!(projection.is_some());

    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":9,"cache_creation_input_tokens":50000,"cache_read_input_tokens":25000,"cache_creation":{"ephemeral_5m_input_tokens":50000,"ephemeral_1h_input_tokens":0}}}"#,
        );
    let projected = maybe_project_non_stream_usage(body, projection.as_ref());
    assert!(projected.usage_capture.projected);
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    assert_eq!(
        usage
            .get("input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        count_external_route_input_tokens(payload_ref(&route)) as i64
    );
    assert_eq!(
        usage
            .get("output_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        9
    );
    assert_eq!(
        usage
            .get("cache_creation_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        0
    );
    assert_eq!(
        usage
            .get("cache_read_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        0
    );
    assert!(usage.get("cache_creation").is_none());
    assert_eq!(
        projected
            .usage_capture
            .raw
            .expect("raw")
            .cache_creation_input_tokens,
        50_000
    );
    assert_eq!(
        projected
            .usage_capture
            .reported
            .expect("reported")
            .cache_creation_input_tokens,
        0
    );
    assert_eq!(
        projected
            .usage_capture
            .reported
            .expect("reported")
            .cache_read_input_tokens,
        0
    );
}

#[test]
fn usage_projection_output_uplift_changes_only_final_reported_usage() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1200,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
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
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    let shaped = projected.usage_capture.shaped.expect("shaped usage");
    let reported = projected.usage_capture.reported.expect("reported usage");

    assert_eq!(shaped.output_tokens, 1200);
    assert_eq!(reported.output_tokens, uplift_tokens(1200, 50));
    assert_eq!(
        usage
            .get("output_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        uplift_tokens(1200, 50) as i64
    );
    assert_eq!(reported.input_tokens, shaped.input_tokens);
    assert_eq!(
        reported.cache_read_input_tokens,
        shaped.cache_read_input_tokens
    );
    assert_eq!(
        reported.cache_creation_input_tokens,
        shaped.cache_creation_input_tokens
    );
}

#[test]
fn usage_projection_output_uplift_only_applies_above_threshold() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":800,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/claude/v1/messages".to_string();
    route.reported_usage = ReportedUsageConfig::default();
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context_with_output_uplift(&route, &pool, 0, false, 10, 1_000, 50)
        .expect("projection");
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let shaped = projected.usage_capture.shaped.expect("shaped usage");
    let reported = projected.usage_capture.reported.expect("reported usage");

    assert_eq!(shaped.output_tokens, 800);
    assert_eq!(reported.output_tokens, 800);
}

#[test]
fn usage_projection_pass_through_keeps_body_unchanged() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let projected = maybe_project_non_stream_usage(body.clone(), None);

    assert_eq!(projected.body, body);
    assert_eq!(
        projected.usage_capture.raw,
        projected.usage_capture.reported
    );
    assert!(!projected.protocol_contamination);
}

#[test]
fn usage_projection_path_skip_non_stream_blocks_external_projection() {
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        skip_non_stream_usage_projection: true,
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0);
    assert!(projection.is_none());
}

#[test]
fn usage_projection_path_skip_non_stream_keeps_external_usage_raw() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":4165,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-opus-4-6");
    route.reported_usage.default = ReportedUsagePathPolicy {
        skip_non_stream_usage_projection: true,
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0);
    assert!(projection.is_none());
    let projected = maybe_project_non_stream_usage(body.clone(), projection.as_ref());

    assert_eq!(projected.body, body);
    assert!(!projected.usage_capture.projected);
    assert_eq!(
        projected.usage_capture.raw.map(|usage| usage.input_tokens),
        Some(4165)
    );
    assert_eq!(
        projected
            .usage_capture
            .reported
            .map(|usage| usage.input_tokens),
        Some(4165)
    );

    let billing = account_billing_from_capture(&route, &pool, projected.usage_capture)
        .expect("billing should be captured");
    assert!(!billing.usage_projection_applied);
    assert_eq!(billing.raw_usage.input_tokens, 4165);
    assert_eq!(billing.shaped_usage.input_tokens, 4165);
    assert_eq!(billing.reported_usage.input_tokens, 4165);
    assert_eq!(billing.reported_usage.output_tokens, 2);
}

#[test]
fn usage_projection_path_skip_non_stream_keeps_stream_projection_enabled() {
    let mut route = test_route("claude-sonnet-4-5");
    payload_mut(&mut route).stream = true;
    route.reported_usage.default = ReportedUsagePathPolicy {
        skip_non_stream_usage_projection: true,
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0);
    assert!(projection.is_some());
}

#[test]
fn usage_projection_repairs_raw_output_from_non_stream_answer_estimate_without_cost_floor() {
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_strategy_type = PromptCacheStrategyType::NoCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"hello world from response"}],"usage":{"input_tokens":1,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
    );

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let estimated_output_tokens = projected.usage_capture.estimated_output_tokens;
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert!(estimated_output_tokens > 0);
    assert_eq!(billing.raw_usage.output_tokens, 0);
    assert_eq!(
        billing.reported_usage.output_tokens,
        estimated_output_tokens
    );
    assert_eq!(
        usage["output_tokens"].as_i64(),
        Some(i64::from(estimated_output_tokens))
    );
}

#[test]
fn usage_projection_repairs_tiny_raw_input_from_request_estimate_without_cost_floor() {
    let mut route = test_route("claude-sonnet-4-5");
    route.prompt_cache_strategy_type = PromptCacheStrategyType::NoCache;
    route.prompt_cache_simulation_mode = PromptCacheSimulationMode::Disabled;
    let request_input_tokens = route.request_input_tokens;
    assert!(request_input_tokens >= 512);

    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":1,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
    );

    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert_eq!(billing.raw_usage.input_tokens, 1);
    assert_eq!(billing.raw_usage.cache_read_input_tokens, 0);
    assert_eq!(billing.raw_usage.cache_creation_input_tokens, 0);
    assert_eq!(billing.reported_usage.input_tokens, request_input_tokens);
    assert_eq!(
        usage["input_tokens"].as_i64(),
        Some(i64::from(request_input_tokens))
    );
}

#[test]
fn usage_projection_sample_rows_stay_within_path_usage_policy_after_cost_floor() {
    struct Sample {
        name: &'static str,
        input_tokens: i32,
        output_tokens: i32,
        cache_read_input_tokens: i32,
        cache_creation_input_tokens: i32,
        cache_read_cap: i32,
        cache_creation_cap: i32,
        output_cap: i32,
        expect_output_repair: bool,
    }

    let samples = [
        Sample {
            name: "tiny-uncached-user-example",
            input_tokens: 1,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_cap: 128,
            cache_creation_cap: 4_096,
            output_cap: 256,
            expect_output_repair: true,
        },
        Sample {
            name: "tiny-cache-read-upstream-row",
            input_tokens: 1,
            output_tokens: 2,
            cache_read_input_tokens: 16,
            cache_creation_input_tokens: 0,
            cache_read_cap: 128,
            cache_creation_cap: 4_096,
            output_cap: 256,
            expect_output_repair: false,
        },
        Sample {
            name: "large-cache-upstream-row",
            input_tokens: 44,
            output_tokens: 665,
            cache_read_input_tokens: 47_778,
            cache_creation_input_tokens: 48_629,
            cache_read_cap: 90_000,
            cache_creation_cap: 40_000,
            output_cap: 900,
            expect_output_repair: false,
        },
        Sample {
            name: "huge-cache-and-output-row",
            input_tokens: 301_153,
            output_tokens: 7_476,
            cache_read_input_tokens: 764_772,
            cache_creation_input_tokens: 764_107,
            cache_read_cap: 700_000,
            cache_creation_cap: 400_000,
            output_cap: 4_096,
            expect_output_repair: false,
        },
    ];

    for sample in samples {
        let mut route = test_route("claude-sonnet-4-5");
        let input_cap = 96;
        configure_usage_projection_test_path(
            &mut route,
            ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(input_cap),
                output: ReportedUsageFieldPolicy::raw(),
                cache_read: ReportedUsageFieldPolicy::preserve(),
                cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(3_000, 1.2),
                final_cache_read_max_tokens: sample.cache_read_cap,
                final_cache_read_jitter_min_tokens: 0,
                final_cache_read_jitter_max_tokens: 0,
                final_cache_creation_max_tokens: sample.cache_creation_cap,
                final_cache_creation_jitter_min_tokens: 0,
                final_cache_creation_jitter_max_tokens: 0,
                final_output_guard_enabled: true,
                output_uplift_min_tokens: 0,
                output_uplift_percent: 0,
                final_output_max_tokens: sample.output_cap,
                final_output_jitter_min_tokens: 0,
                final_output_jitter_max_tokens: 0,
                ..ReportedUsagePathPolicy::default()
            },
        );
        let mut pool = test_pool("http://pool.example.com", false);
        pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
        let projection = projection_context_with_cost_floor(&route, &pool, 0)
            .unwrap_or_else(|| panic!("projection for {}", sample.name));

        let nested_cache_creation = if sample.cache_creation_input_tokens > 0 {
            format!(
                r#","cache_creation":{{"ephemeral_5m_input_tokens":{},"ephemeral_1h_input_tokens":0}}"#,
                sample.cache_creation_input_tokens
            )
        } else {
            String::new()
        };
        let body = Bytes::from(format!(
            r#"{{"type":"message","content":[{{"type":"text","text":"sample response body for usage policy regression"}}],"usage":{{"input_tokens":{},"output_tokens":{},"cache_creation_input_tokens":{},"cache_read_input_tokens":{}{}}}}}"#,
            sample.input_tokens,
            sample.output_tokens,
            sample.cache_creation_input_tokens,
            sample.cache_read_input_tokens,
            nested_cache_creation,
        ));

        let projected = maybe_project_non_stream_usage(body, Some(&projection));
        let billing = account_billing_from_capture(&route, &pool, projected.usage_capture)
            .unwrap_or_else(|| panic!("billing for {}", sample.name));
        let value: serde_json::Value =
            serde_json::from_slice(&projected.body).expect("projected json");
        let usage = value.get("usage").expect("usage object");

        assert_eq!(
            billing.raw_usage.input_tokens, sample.input_tokens,
            "{} raw input",
            sample.name
        );
        assert_eq!(
            billing.raw_usage.output_tokens, sample.output_tokens,
            "{} raw output",
            sample.name
        );
        assert_eq!(
            billing.raw_usage.cache_read_input_tokens, sample.cache_read_input_tokens,
            "{} raw cache read",
            sample.name
        );
        assert_eq!(
            billing.raw_usage.cache_creation_input_tokens, sample.cache_creation_input_tokens,
            "{} raw cache creation",
            sample.name
        );

        assert!(
            billing.reported_usage.input_tokens <= input_cap,
            "{} final input {} should respect path input sample max",
            sample.name,
            billing.reported_usage.input_tokens
        );
        assert!(
            billing.reported_usage.cache_read_input_tokens <= sample.cache_read_cap,
            "{} final cache read {} should respect path final cache read cap {}",
            sample.name,
            billing.reported_usage.cache_read_input_tokens,
            sample.cache_read_cap
        );
        assert!(
            billing.reported_usage.cache_creation_input_tokens <= sample.cache_creation_cap,
            "{} final cache creation {} should respect path final cache creation cap {}",
            sample.name,
            billing.reported_usage.cache_creation_input_tokens,
            sample.cache_creation_cap
        );
        assert!(
            billing.reported_usage.output_tokens <= sample.output_cap,
            "{} final output {} should respect path final output cap {}",
            sample.name,
            billing.reported_usage.output_tokens,
            sample.output_cap
        );
        if sample.expect_output_repair {
            assert!(
                billing.reported_usage.output_tokens > sample.output_tokens,
                "{} should use response body output estimate",
                sample.name
            );
        }
        assert_eq!(
            billing.reported_usage.total_input_tokens,
            billing
                .reported_usage
                .input_tokens
                .saturating_add(billing.reported_usage.cache_read_input_tokens)
                .saturating_add(billing.reported_usage.cache_creation_input_tokens),
            "{} total input should match final standard fields",
            sample.name
        );
        assert_eq!(
            usage["input_tokens"].as_i64(),
            Some(i64::from(billing.reported_usage.input_tokens)),
            "{} returned input",
            sample.name
        );
        assert_eq!(
            usage["output_tokens"].as_i64(),
            Some(i64::from(billing.reported_usage.output_tokens)),
            "{} returned output",
            sample.name
        );
        assert_eq!(
            usage["cache_read_input_tokens"].as_i64(),
            Some(i64::from(billing.reported_usage.cache_read_input_tokens)),
            "{} returned cache read",
            sample.name
        );
        assert_eq!(
            usage["cache_creation_input_tokens"].as_i64(),
            Some(i64::from(
                billing.reported_usage.cache_creation_input_tokens
            )),
            "{} returned cache creation",
            sample.name
        );
    }
}

#[test]
fn usage_projection_shapes_uncached_non_stream_usage_by_path_policy() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":4165,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-opus-4-6");
    route.request_input_tokens = 4165;
    route.prompt_cache_target_read_ratio = 0.5;
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(1),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0).expect("projection");
    let projected = maybe_project_non_stream_usage(body.clone(), Some(&projection));

    assert_ne!(projected.body, body);
    assert!(projected.usage_capture.projected);
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");
    assert_eq!(usage["input_tokens"].as_i64().unwrap(), 1);
    assert_eq!(usage["output_tokens"].as_i64().unwrap(), 2);
    assert_eq!(usage["cache_read_input_tokens"].as_i64().unwrap(), 0);
    assert_eq!(usage["cache_creation_input_tokens"].as_i64().unwrap(), 4164);
    assert_projected_cache_creation_consistent(usage);
    assert_eq!(
        projected.usage_capture.raw.map(|usage| usage.input_tokens),
        Some(4165)
    );
    let reported = projected.usage_capture.reported.expect("reported usage");
    assert_eq!(reported.input_tokens, 1);
    assert_eq!(reported.cache_read_input_tokens, 0);
    assert_eq!(reported.cache_creation_input_tokens, 4164);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_stream_capture_uses_latest_projected_reported_usage() {
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        reported: Some(CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 10_000,
            output_tokens: 1,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 110_000,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        }),
        ..ExternalUsageCapture::default()
    }));

    let event =
            br#"data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":120000}}

"#;

    let out = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let text = std::str::from_utf8(&out).expect("event text");
    let event_input = event_usage_i64(text, "input_tokens");
    let reported = capture.lock().reported.expect("reported usage");

    assert!((1..=96).contains(&event_input));
    assert_eq!(reported.input_tokens as i64, event_input);
    assert!(reported.input_tokens < 10_000);
    assert!(reported.cache_read_input_tokens > 0);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

/// A non-streaming request without any cache breakpoint, or whose marked prefix is below the
/// model minimum, keeps the external upstream usage exactly as `skipNonStreamUsageProjection`
/// would; streaming requests are still shaped.
/// Accounts follow the same switches as local requests: by default a request long enough as
/// a whole is shaped by the path strategy whether or not it is marked; with the strict check on for
/// a request kind, a request the Anthropic API would not cache (no breakpoint, or a prefix below
/// the model minimum) keeps upstream usage.
#[test]
fn usage_projection_strict_cache_eligibility_is_switchable_per_stream_kind() {
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let strict = |route: &mut DispatchRequest, stream: bool, non_stream: bool| {
        route.reported_usage.default.strict_cache_eligibility_stream = stream;
        route
            .reported_usage
            .default
            .strict_cache_eligibility_non_stream = non_stream;
        for policy in std::iter::once(&mut route.reported_usage.default) {
            policy.strict_cache_eligibility_stream = stream;
            policy.strict_cache_eligibility_non_stream = non_stream;
        }
        route.reset_preparation_cache();
    };
    let unmarked = |stream: bool| {
        let mut route = test_route("claude-sonnet-4-5");
        if let Some(payload) =
            crate::platform::claude::request_cache::test_support::payload_mut(&mut route.ctx.facts)
        {
            payload.system.as_mut().unwrap()[0].cache_control = None;
            payload.stream = stream;
        }
        route.reset_preparation_cache();
        route
    };
    // The 42-token haiku shape seen in production: marked, but far below Haiku 4.5's minimum.
    let short = |stream: bool| {
        let mut route = test_route("claude-haiku-4-5-20251001");
        if let Some(payload) =
            crate::platform::claude::request_cache::test_support::payload_mut(&mut route.ctx.facts)
        {
            payload.system.as_mut().unwrap()[0].text = "Reply with one word.".to_string();
            payload.stream = stream;
        }
        route.request_input_tokens = 42;
        route.reset_preparation_cache();
        route
    };

    // Default: no strict check, unmarked requests are shaped too; a request shorter than the
    // model minimum as a whole (the 42-token probe) still keeps upstream usage.
    for stream in [true, false] {
        assert!(
            projection_context(&unmarked(stream), &pool, 0).is_some(),
            "stream={stream}"
        );
        assert!(
            projection_context(&short(stream), &pool, 0).is_none(),
            "stream={stream}"
        );
    }

    for stream in [true, false] {
        for (strict_stream, strict_non_stream) in [(true, false), (false, true), (true, true)] {
            let checked = if stream {
                strict_stream
            } else {
                strict_non_stream
            };
            let label = format!("stream={stream} strict=({strict_stream},{strict_non_stream})");
            let mut route = unmarked(stream);
            strict(&mut route, strict_stream, strict_non_stream);
            assert_eq!(
                projection_context(&route, &pool, 0).is_none(),
                checked,
                "unmarked {label}"
            );
            let mut route = short(stream);
            strict(&mut route, strict_stream, strict_non_stream);
            assert!(
                projection_context(&route, &pool, 0).is_none(),
                "short {label}"
            );
            let mut marked = test_route("claude-sonnet-4-5");
            if let Some(payload) = crate::platform::claude::request_cache::test_support::payload_mut(
                &mut marked.ctx.facts,
            ) {
                payload.stream = stream;
            }
            strict(&mut marked, strict_stream, strict_non_stream);
            assert!(
                projection_context(&marked, &pool, 0).is_some(),
                "marked {label}"
            );
        }
    }

    // A raw body that only sets top-level cache_control (automatic caching) passes the check.
    let raw = serde_json::json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 8,
        "system": [{"type": "text", "text": "You are a careful coding assistant. ".repeat(200)}],
        "messages": [{"role": "user", "content": "hello"}],
        "stream": false
    });
    let mut unmarked_raw = raw_test_route(raw.to_string().as_bytes());
    assert!(projection_context(&unmarked_raw, &pool, 0).is_some());
    strict(&mut unmarked_raw, false, true);
    assert!(projection_context(&unmarked_raw, &pool, 0).is_none());
    let mut automatic = raw.clone();
    automatic["cache_control"] = serde_json::json!({"type": "ephemeral"});
    let mut automatic_raw = raw_test_route(automatic.to_string().as_bytes());
    strict(&mut automatic_raw, false, true);
    assert!(projection_context(&automatic_raw, &pool, 0).is_some());
}

#[test]
fn usage_projection_treats_upstream_cache_read_as_evidence_not_value() {
    let mut route = test_route("claude-sonnet-4-5");
    route.reported_usage.default = ReportedUsagePathPolicy {
        input: ReportedUsageFieldPolicy::sample_input_max(96),
        ..ReportedUsagePathPolicy::default()
    };
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    assert!(projection.raw_input_tokens > 96);

    let small_read = maybe_project_non_stream_usage(
        Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":1}}"#,
        ),
        Some(&projection),
    );
    let sentinel_read = maybe_project_non_stream_usage(
        Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":120000}}"#,
        ),
        Some(&projection),
    );

    assert_eq!(small_read.body, sentinel_read.body);
    assert_eq!(
        small_read.usage_capture.reported,
        sentinel_read.usage_capture.reported
    );
    assert_eq!(
        small_read
            .usage_capture
            .raw
            .expect("small raw usage")
            .cache_read_input_tokens,
        1
    );
    assert_eq!(
        sentinel_read
            .usage_capture
            .raw
            .expect("sentinel raw usage")
            .cache_read_input_tokens,
        120_000
    );
    let reported = sentinel_read
        .usage_capture
        .reported
        .expect("reported usage");
    assert!((1..=96).contains(&reported.input_tokens));
    assert!(reported.cache_read_input_tokens > 0);
    assert_ne!(reported.cache_read_input_tokens, 120_000);
    assert_eq!(
        reported.total_input_tokens,
        reported
            .input_tokens
            .saturating_add(reported.cache_read_input_tokens)
            .saturating_add(reported.cache_creation_input_tokens)
    );
}

#[test]
fn usage_projection_updates_account_cache_after_success() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("claude-sonnet-4-5");
    route.ctx.endpoint = "/claude/v1/messages".to_string();
    route.reported_usage = ReportedUsageConfig::default();
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let first_projection = projection_context(&route, &pool, 0).expect("first projection");
    let first = maybe_project_non_stream_usage(body.clone(), Some(&first_projection));
    let first_value: serde_json::Value =
        serde_json::from_slice(&first.body).expect("first projected json");
    let first_usage = first_value.get("usage").expect("first usage");
    assert_eq!(
        first_usage
            .get("cache_read_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default(),
        0
    );
    assert!(
        first_usage
            .get("cache_creation_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default()
            > 0
    );
    first_projection.record_success();

    payload_mut(&mut route).messages.extend([
        Message {
            role: "assistant".to_string(),
            content: serde_json::json!("ready"),
        },
        Message {
            role: "user".to_string(),
            content: serde_json::json!("continue external projection session"),
        },
    ]);
    refresh_test_route_derived_state(&mut route);
    let second_projection = projection_context(&route, &pool, 0).expect("second projection");
    let second = maybe_project_non_stream_usage(body, Some(&second_projection));
    let second_value: serde_json::Value =
        serde_json::from_slice(&second.body).expect("second projected json");
    let second_usage = second_value.get("usage").expect("second usage");
    assert!(
        second_usage
            .get("cache_read_input_tokens")
            .and_then(|value| value.as_i64())
            .unwrap_or_default()
            > 0
    );
}

#[test]
fn usage_projection_uses_resolved_model_without_mutating_payload_model() {
    let body = Bytes::from_static(
            br#"{"type":"message","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#,
        );
    let mut route = test_route("sonnet");
    route.ctx.endpoint = "/claude/v1/messages".to_string();
    route.reported_usage = ReportedUsageConfig::default();
    route.resolution.upstream_model = Some("claude-sonnet-4-5".to_string());
    route.resolution.source = Some("alias".to_string());
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;

    let projection = projection_context(&route, &pool, 0).expect("projection");
    let projected = maybe_project_non_stream_usage(body, Some(&projection));
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");

    assert_eq!(payload_ref(&route).model, "sonnet");
    assert_eq!(billing.pricing_model.as_deref(), Some("claude-sonnet-4-5"));
    assert!(billing.pricing_available);
}

#[test]
fn non_stream_zero_output_repair_feeds_route_shaping() {
    let mut route = test_route("claude-sonnet-4-6");
    configure_usage_projection_test_path(&mut route, ReportedUsagePathPolicy::default());
    let pool = zero_repair_pool();
    let projection = projection_context(&route, &pool, 0).expect("route shaping projection");
    let ctx =
        zero_usage_repair::ZeroUsageRepairContext::for_attempt(&route, &pool, Some(&projection))
            .expect("repair context");
    let body = Bytes::from(
        serde_json::json!({
            "type": "message",
            "content": [{"type": "text", "text": ZERO_USAGE_REPLY_TEXT}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0}
        })
        .to_string(),
    );
    let projected = process_non_stream_response_usage_with_repair(
        body,
        Some(&route),
        Some(&projection),
        std::iter::empty::<String>(),
        Some(ctx.clone()),
    );
    assert!(projected.usage_capture.projected);
    let reported = projected.usage_capture.reported.expect("reported usage");
    assert!(reported.output_tokens > 0, "{reported:?}");
    assert!(reported.total_input_tokens > 0, "{reported:?}");

    // 只有输出为 0：补出来的输出作为原始用量参与整形。
    let body = Bytes::from(
        serde_json::json!({
            "type": "message",
            "content": [{"type": "text", "text": ZERO_USAGE_REPLY_TEXT}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 900, "output_tokens": 0}
        })
        .to_string(),
    );
    let projected = process_non_stream_response_usage_with_repair(
        body,
        Some(&route),
        Some(&projection),
        std::iter::empty::<String>(),
        Some(ctx),
    );
    assert!(projected.usage_capture.projected);
    let raw = projected.usage_capture.raw.expect("raw usage");
    assert_eq!(raw.input_tokens, 900);
    assert!(raw.output_tokens > 0);
    assert!(projected.usage_capture.reported.unwrap().output_tokens > 0);
    assert_eq!(
        projected.usage_capture.usage_estimate_reason.as_deref(),
        Some("zero_upstream_output")
    );
}
