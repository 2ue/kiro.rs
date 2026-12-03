use super::*;

#[test]
fn non_stream_missing_usage_injects_estimated_billing_body() {
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn"}"#,
    );
    let route = test_route("claude-opus-4-6");
    let pool = test_pool("http://pool.example.com", false);

    let projected =
        process_non_stream_response_usage(body, Some(&route), None, std::iter::empty::<String>());
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("estimated usage");

    assert!(projected.usage_capture.usage_estimated);
    assert_eq!(
        projected.usage_capture.usage_estimate_reason.as_deref(),
        Some("missing_upstream_usage")
    );
    assert!(usage["input_tokens"].as_i64().unwrap() > 0);
    assert!(usage["output_tokens"].as_i64().unwrap() >= 0);

    let billing = account_billing_from_capture(&route, &pool, projected.usage_capture)
        .expect("billing should be captured");
    assert!(billing.usage_estimated);
    assert_eq!(
        billing.usage_estimate_reason.as_deref(),
        Some("missing_upstream_usage")
    );
    assert_eq!(billing.usage_candidate_path, None);
    assert!(billing.reported_usage.input_tokens > 0);
}

#[test]
fn non_stream_stop_reason_is_captured_for_account_usage_records() {
    let route = test_route("claude-opus-4-6");

    let anthropic = process_non_stream_response_usage(
        Bytes::from_static(
            br#"{"type":"message","content":[{"type":"text","text":"partial"}],"stop_reason":"max_tokens","usage":{"input_tokens":10,"output_tokens":20}}"#,
        ),
        Some(&route),
        None,
        std::iter::empty::<String>(),
    );
    assert_eq!(
        anthropic.usage_capture.downstream_stop_reason.as_deref(),
        Some("max_tokens")
    );

    let openai = process_non_stream_response_usage(
        Bytes::from_static(
            br#"{"choices":[{"message":{"content":"partial"},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":20}}"#,
        ),
        Some(&route),
        None,
        std::iter::empty::<String>(),
    );
    assert_eq!(
        openai.usage_capture.downstream_stop_reason.as_deref(),
        Some("max_tokens")
    );
}

#[test]
fn non_stream_unknown_json_without_usage_injects_estimated_usage_and_billing() {
    let body = Bytes::from_static(
        br#"{"id":"chatcmpl_fake","choices":[{"message":{"role":"assistant","content":"OK"}}],"model":"claude-opus-4-6"}"#,
    );
    let route = test_route("claude-opus-4-6");
    let pool = test_pool("http://pool.example.com", false);

    let projected =
        process_non_stream_response_usage(body, Some(&route), None, std::iter::empty::<String>());
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("estimated usage");

    assert!(projected.usage_capture.usage_estimated);
    assert_eq!(
        projected.usage_capture.usage_estimate_reason.as_deref(),
        Some("unrecognized_success_body")
    );
    assert!(usage["input_tokens"].as_i64().unwrap() > 0);
    assert!(usage["output_tokens"].as_i64().unwrap() > 0);

    let billing = account_billing_from_capture(&route, &pool, projected.usage_capture)
        .expect("billing should be captured");
    assert!(billing.usage_estimated);
    assert_eq!(
        billing.usage_estimate_reason.as_deref(),
        Some("unrecognized_success_body")
    );
    assert_eq!(billing.usage_candidate_path, None);
    assert!(billing.reported_usage.input_tokens > 0);
    assert!(billing.reported_usage.output_tokens > 0);
}

#[test]
fn non_stream_unknown_text_without_usage_records_estimated_billing_without_rewriting_body() {
    let body = Bytes::from_static(b"OK");
    let route = test_route("claude-opus-4-6");
    let pool = test_pool("http://pool.example.com", false);

    let projected = process_non_stream_response_usage(
        body.clone(),
        Some(&route),
        None,
        std::iter::empty::<String>(),
    );

    assert_eq!(projected.body, body);
    assert!(projected.usage_capture.usage_estimated);
    assert_eq!(
        projected.usage_capture.usage_estimate_reason.as_deref(),
        Some("unrecognized_success_body")
    );

    let billing = account_billing_from_capture(&route, &pool, projected.usage_capture)
        .expect("billing should be captured");
    assert!(billing.usage_estimated);
    assert_eq!(
        billing.usage_estimate_reason.as_deref(),
        Some("unrecognized_success_body")
    );
    assert!(billing.reported_usage.input_tokens > 0);
    assert_eq!(billing.reported_usage.output_tokens, 0);
}

#[test]
fn openai_stream_usage_keeps_local_shaping_separate_from_raw_billing() {
    let route = test_route("claude-opus-4-6");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        stream_response_mode: Some(StreamResponseMode::EventPassthrough),
        ..ExternalUsageCapture::default()
    }));
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"prompt_tokens":1234,"completion_tokens":56,"total_tokens":1290}}

"#;

    let rewritten = rewrite_sse_event_usage(event, Some(&projection), Some(&capture));
    let value = event_data_value(&rewritten);
    assert_eq!(value["usage"]["output_tokens"], 56);

    let billing = account_billing_from_capture_ref(&route, &pool, &capture)
        .expect("stream usage should produce billing");
    assert_eq!(billing.raw_usage.input_tokens, 1234);
    assert_eq!(billing.raw_usage.output_tokens, 56);
    assert_eq!(billing.shaped_usage.output_tokens, 56);
    assert_eq!(
        value["usage"]["input_tokens"].as_i64(),
        Some(billing.reported_usage.input_tokens as i64)
    );
    assert!(billing.usage_projection_applied);
    assert!(!billing.usage_estimated);
}

#[test]
fn openai_usage_is_captured_for_stream_account_billing() {
    let route = test_route("claude-opus-4-6");
    let pool = test_pool("http://pool.example.com", false);
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        stream_response_mode: Some(StreamResponseMode::EventPassthrough),
        ..ExternalUsageCapture::default()
    }));

    capture_sse_event_usage(
        br#"event: message_delta
data: {"type":"message_delta","usage":{"prompt_tokens":1234,"completion_tokens":56,"total_tokens":1290}}

"#,
        None,
        Some(&capture),
    );

    let billing = account_billing_from_capture_ref(&route, &pool, &capture)
        .expect("stream usage should produce billing");
    assert_eq!(billing.raw_usage.input_tokens, 1234);
    assert_eq!(billing.raw_usage.output_tokens, 56);
    assert_eq!(billing.reported_usage.input_tokens, 1234);
    assert_eq!(billing.reported_usage.output_tokens, 56);
    assert!(!billing.usage_estimated);
    assert_eq!(
        billing.usage_candidate_path, None,
        "stream captures do not assign a non-stream candidate path"
    );
}

#[test]
fn openai_usage_is_normalized_for_non_stream_account_body() {
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"OK"}],"usage":{"prompt_tokens":11,"completion_tokens":3,"total_tokens":14}}"#,
    );
    let route = test_route("claude-opus-4-6");
    let pool = test_pool("http://pool.example.com", false);

    let projected = maybe_project_non_stream_usage(body, None);
    let value: serde_json::Value = serde_json::from_slice(&projected.body).expect("projected json");
    let usage = value.get("usage").expect("usage object");

    assert_eq!(usage["input_tokens"], 11);
    assert_eq!(usage["output_tokens"], 3);
    assert_eq!(
        projected.usage_capture.raw.map(|usage| usage.input_tokens),
        Some(11)
    );
    assert_eq!(
        projected.usage_capture.usage_candidate_path.as_deref(),
        Some("$.usage")
    );

    let billing = account_billing_from_capture(&route, &pool, projected.usage_capture)
        .expect("billing should be captured");
    assert_eq!(billing.raw_usage.input_tokens, 11);
    assert_eq!(billing.reported_usage.output_tokens, 3);
    assert_eq!(billing.usage_candidate_path.as_deref(), Some("$.usage"));
    assert!(!billing.usage_estimated);
}

#[test]
fn stream_missing_usage_builds_estimated_billable_account_billing() {
    let route = test_route("claude-opus-4-6");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    pool.stream_response_mode = Some(StreamResponseMode::EventPassthrough);
    let projection = projection_context(&route, &pool, 0).expect("projection");
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        request_input_tokens: Some(route.request_input_tokens),
        stream_response_mode: Some(StreamResponseMode::EventPassthrough),
        ..ExternalUsageCapture::default()
    }));
    let chunk = Bytes::from_static(
        br#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello world"}}

"#,
    );
    let output_tokens = estimate_external_stream_output_tokens(&chunk);

    let billing = account_billing_from_stream_estimate(
        &route,
        &pool,
        &capture,
        Some(&projection),
        output_tokens,
    )
    .expect("estimated stream billing");

    assert!(billing.usage_estimated);
    assert_eq!(
        billing.usage_estimate_reason.as_deref(),
        Some("missing_stream_usage")
    );
    assert_eq!(
        billing.usage_candidate_path.as_deref(),
        Some("$stream.estimated")
    );
    assert_eq!(
        billing.stream_response_mode.as_deref(),
        Some(StreamResponseMode::EventPassthrough.as_str())
    );
    assert!(billing.pricing_available);
    assert!(billing.billable_cost_usd > 0.0);
    assert!(billing.reported_usage.input_tokens > 0);
    assert!(billing.reported_usage.output_tokens > 0);
}

#[test]
fn stream_output_token_estimator_counts_text_thinking_and_tool_events() {
    let chunk = Bytes::from_static(
        br#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"hello world"}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"thinking_delta","thinking":"reasoning text"}}

"#,
    );

    assert!(estimate_external_stream_output_tokens(&chunk) >= 3);
}

#[test]
fn stream_passthrough_does_not_rewrite_usage_when_projection_is_disabled() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

"#;
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let out = process_sse_event_with_plan(
        event,
        None,
        Some(&capture),
        None,
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );

    assert_eq!(out, event);
    let capture = capture.lock().clone();
    assert!(!capture.projected);
    assert_eq!(capture.raw.expect("raw").input_tokens, 100000);
    assert_eq!(capture.reported.expect("reported").input_tokens, 100000);
}

#[test]
fn stream_stop_reason_is_captured_for_account_usage_records() {
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));

    capture_sse_event_usage(
        br#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"input_tokens":10,"output_tokens":20}}

"#,
        None,
        Some(&capture),
    );
    assert_eq!(
        capture.lock().downstream_stop_reason.as_deref(),
        Some("max_tokens")
    );

    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    capture_sse_event_usage(
        br#"data: {"choices":[{"delta":{"content":"partial"},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":20}}

"#,
        None,
        Some(&capture),
    );
    assert_eq!(
        capture.lock().downstream_stop_reason.as_deref(),
        Some("max_tokens")
    );
}

#[test]
fn non_stream_partial_zero_usage_is_estimated_when_route_keeps_upstream_usage() {
    let route = test_route("claude-sonnet-4-6");
    let pool = zero_repair_pool();
    let request_estimate = estimated_external_request_input_tokens(&route, None);
    assert!(request_estimate > 0);
    let repair = || zero_usage_repair::ZeroUsageRepairContext::for_attempt(&route, &pool, None);

    // 输入为 0、输出正常：只补输入。
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":0,"output_tokens":25}}"#,
    );
    let projected = process_non_stream_response_usage_with_repair(
        body,
        Some(&route),
        None,
        std::iter::empty::<String>(),
        repair(),
    );
    let value: serde_json::Value = serde_json::from_slice(&projected.body).unwrap();
    assert_eq!(value["usage"]["input_tokens"], request_estimate);
    assert_eq!(value["usage"]["output_tokens"], 25);
    assert_eq!(
        projected.usage_capture.usage_estimate_reason.as_deref(),
        Some("zero_upstream_input")
    );
    let billing =
        account_billing_from_capture(&route, &pool, projected.usage_capture).expect("billing");
    assert!(billing.usage_estimated);
    assert_eq!(billing.raw_usage.input_tokens, request_estimate);
    assert_eq!(billing.raw_usage.output_tokens, 25);

    // 输入正常、输出为 0：按回复内容估算输出。
    let body = Bytes::from(
        serde_json::json!({
            "type": "message",
            "content": [{"type": "text", "text": ZERO_USAGE_REPLY_TEXT}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 300, "output_tokens": 0}
        })
        .to_string(),
    );
    let projected = process_non_stream_response_usage_with_repair(
        body,
        Some(&route),
        None,
        std::iter::empty::<String>(),
        repair(),
    );
    let value: serde_json::Value = serde_json::from_slice(&projected.body).unwrap();
    assert_eq!(value["usage"]["input_tokens"], 300);
    let output = value["usage"]["output_tokens"].as_i64().unwrap();
    assert!(output > 0, "{value}");
    assert_eq!(
        i64::from(projected.usage_capture.raw.unwrap().output_tokens),
        output
    );
    assert_eq!(
        projected.usage_capture.usage_estimate_reason.as_deref(),
        Some("zero_upstream_output")
    );
}

#[test]
fn non_stream_partial_zero_usage_is_untouched_for_pass_through_accounts_or_disabled_route() {
    let mut route = test_route("claude-sonnet-4-6");
    let pass_through = test_pool("http://pool.example.com", false);
    assert!(
        zero_usage_repair::ZeroUsageRepairContext::for_attempt(&route, &pass_through, None)
            .is_none()
    );
    route.zero_usage_repair.input.enabled = false;
    route.zero_usage_repair.output.enabled = false;
    assert!(
        zero_usage_repair::ZeroUsageRepairContext::for_attempt(&route, &zero_repair_pool(), None)
            .is_none()
    );
    let body = Bytes::from_static(
        br#"{"type":"message","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":0,"output_tokens":25}}"#,
    );
    let projected = process_non_stream_response_usage_with_repair(
        body.clone(),
        Some(&route),
        None,
        std::iter::empty::<String>(),
        None,
    );
    assert_eq!(projected.body, body);
    assert!(!projected.usage_capture.usage_estimated);
}

#[test]
fn non_stream_all_zero_usage_with_empty_reply_uses_output_fallback() {
    let mut route = test_route("claude-sonnet-4-6");
    route.zero_usage_repair.output.fallback = crate::config::ZeroUsageFallback::Range;
    route.zero_usage_repair.output.min_tokens = 4;
    route.zero_usage_repair.output.max_tokens = 6;
    let pool = zero_repair_pool();
    let body = Bytes::from_static(
        br#"{"type":"message","content":[],"stop_reason":"end_turn","usage":{"input_tokens":0,"output_tokens":0}}"#,
    );
    let projected = process_non_stream_response_usage_with_repair(
        body,
        Some(&route),
        None,
        std::iter::empty::<String>(),
        zero_usage_repair::ZeroUsageRepairContext::for_attempt(&route, &pool, None),
    );
    let value: serde_json::Value = serde_json::from_slice(&projected.body).unwrap();
    let output = value["usage"]["output_tokens"].as_i64().unwrap();
    assert!((4..=6).contains(&output), "{value}");
    assert!(value["usage"]["input_tokens"].as_i64().unwrap() > 0);
    assert_eq!(
        i64::from(projected.usage_capture.raw.unwrap().output_tokens),
        output
    );
    assert_eq!(
        i64::from(projected.usage_capture.reported.unwrap().output_tokens),
        output
    );

    // 兜底为保持估算时与现状一致：输出仍是 0。
    let mut keep_route = test_route("claude-sonnet-4-6");
    keep_route.zero_usage_repair.output.fallback = crate::config::ZeroUsageFallback::Keep;
    let projected = process_non_stream_response_usage_with_repair(
        Bytes::from_static(
            br#"{"type":"message","content":[],"stop_reason":"end_turn","usage":{"input_tokens":0,"output_tokens":0}}"#,
        ),
        Some(&keep_route),
        None,
        std::iter::empty::<String>(),
        zero_usage_repair::ZeroUsageRepairContext::for_attempt(&keep_route, &pool, None),
    );
    let value: serde_json::Value = serde_json::from_slice(&projected.body).unwrap();
    assert_eq!(value["usage"]["output_tokens"], 0);
}

#[test]
fn stream_zero_usage_repairs_only_the_final_usage_event() {
    let mut route = test_route("claude-sonnet-4-6");
    payload_mut(&mut route).stream = true;
    refresh_test_route_derived_state(&mut route);
    let pool = zero_repair_pool();
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        zero_usage_repair: zero_usage_repair::ZeroUsageRepairContext::for_attempt(
            &route, &pool, None,
        ),
        ..ExternalUsageCapture::default()
    }));
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    let message_start = external_sse_event(
        "message_start",
        serde_json::json!({
            "type": "message_start",
            "message": {"id": "m", "type": "message", "role": "assistant", "content": [],
                        "model": "claude-sonnet-4-6", "usage": {"input_tokens": 0, "output_tokens": 0}}
        }),
    );
    let message_delta = external_sse_event(
        "message_delta",
        serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 0}
        }),
    );
    let mut downstream = Vec::new();
    for event in [
        message_start.clone(),
        external_sse_text_start(),
        external_sse_text_delta(ZERO_USAGE_REPLY_TEXT),
        external_sse_text_stop(),
        message_delta,
    ] {
        downstream.push(process_sse_event_with_plan_and_transcript(
            event.as_bytes(),
            None,
            Some(&capture),
            None,
            plan,
            None,
            None,
        ));
    }
    assert_eq!(downstream[0], message_start.as_bytes());
    let delta = event_data_value(&downstream[4]);
    let request_estimate = estimated_external_request_input_tokens(&route, None);
    assert_eq!(delta["usage"]["input_tokens"], request_estimate);
    assert!(
        delta["usage"]["output_tokens"].as_i64().unwrap() > 0,
        "{delta}"
    );
    assert_eq!(delta["delta"]["stop_reason"], "end_turn");
    let capture = capture.lock();
    let raw = capture.raw.expect("raw usage");
    assert_eq!(raw.input_tokens, request_estimate);
    assert!(raw.output_tokens > 0);
    assert_eq!(
        capture.usage_estimate_reason.as_deref(),
        Some("zero_upstream_input_output")
    );
}

#[test]
fn stream_normal_usage_is_not_reparsed_or_changed() {
    let route = test_route("claude-sonnet-4-6");
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        zero_usage_repair: zero_usage_repair::ZeroUsageRepairContext::for_attempt(
            &route,
            &zero_repair_pool(),
            None,
        ),
        ..ExternalUsageCapture::default()
    }));
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    for event in external_stream_success_steps("msg_normal", "hello", 120, 9)
        .into_iter()
        .filter_map(|step| match step {
            ExternalStreamFakeStep::Chunk(bytes) => Some(bytes),
            _ => None,
        })
    {
        let out = process_sse_event_with_plan_and_transcript(
            &event,
            None,
            Some(&capture),
            None,
            plan,
            None,
            None,
        );
        assert_eq!(out, event);
    }
    assert!(!capture.lock().usage_estimated);
}

#[test]
fn upstream_response_model_is_captured_before_rewrite_and_reaches_billing() {
    let route = test_route("claude-sonnet-4-6");
    let pool = test_pool("http://pool.example.com", false);
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    let message_start = external_sse_message_start("msg_model", 40);
    let out = process_sse_event_with_plan_and_transcript(
        message_start.as_bytes(),
        None,
        Some(&capture),
        None,
        plan,
        None,
        Some("claude-fable-5-2"),
    );
    assert_eq!(
        event_data_value(&out)["message"]["model"],
        "claude-fable-5-2"
    );
    // 换号重放的第二个 message_start 不覆盖第一次记下的值。
    let second = message_start.replace("claude-sonnet-4-6", "claude-opus-4-8");
    process_sse_event_with_plan_and_transcript(
        second.as_bytes(),
        None,
        Some(&capture),
        None,
        plan,
        None,
        Some("claude-fable-5-2"),
    );
    assert_eq!(
        capture.lock().upstream_response_model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    process_sse_event_with_plan_and_transcript(
        external_sse_message_delta(40, 3).as_bytes(),
        None,
        Some(&capture),
        None,
        plan,
        None,
        Some("claude-fable-5-2"),
    );
    let billing = account_billing_from_capture_ref(&route, &pool, &capture).expect("billing");
    assert_eq!(
        billing.upstream_response_model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    // 只用于记录顶层字段，不随计费明细序列化。
    assert!(
        !serde_json::to_string(&billing)
            .unwrap()
            .contains("upstreamResponseModel")
    );

    let projected = process_non_stream_response_usage(
        Bytes::from_static(
            br#"{"type":"message","model":"claude-opus-4-8","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":5,"output_tokens":2}}"#,
        ),
        Some(&route),
        None,
        std::iter::empty::<String>(),
    );
    assert_eq!(
        projected.usage_capture.upstream_response_model.as_deref(),
        Some("claude-opus-4-8")
    );
}

#[test]
fn raw_usage_source_changes_only_raw_statistics_for_chunked_stream() {
    let route = test_route("claude-sonnet-4-6");
    let mut pool = test_pool("https://example.com", true);
    let mut results = Vec::new();
    for source in [RawUsageSource::LegacyMax, RawUsageSource::UpstreamLast] {
        pool.raw_usage_source = source;
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
        let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
        let input = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":262393,\"output_tokens\":0}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":1,\"output_tokens\":75,\"cache_read_input_tokens\":97321,\"cache_creation_input_tokens\":20816,\"cache_creation\":{\"ephemeral_1h_input_tokens\":20816}}}\n\n";
        let mut buffer = Vec::new();
        let mut output = Vec::new();
        for chunk in input.chunks(13) {
            buffer.extend_from_slice(chunk);
            output.extend(drain_sse_events(
                &mut buffer,
                None,
                Some(&capture),
                None,
                plan,
            ));
        }
        assert!(buffer.is_empty());
        assert_eq!(output, input);
        let billing = account_billing_from_capture_ref(&route, &pool, &capture).unwrap();
        assert_eq!(billing.raw_usage_source, source);
        results.push(billing);
    }
    assert_eq!(results[0].raw_usage.input_tokens, 262393);
    assert_eq!(results[1].raw_usage.input_tokens, 1);
    assert!(results[0].raw_cost_usd > results[1].raw_cost_usd);
    let mut old = serde_json::to_value(&results[0]).unwrap();
    let mut new = serde_json::to_value(&results[1]).unwrap();
    for key in [
        "rawCostUsage",
        "rawUsageSource",
        "rawUsage",
        "rawCostUsd",
        "profitUsd",
        "costFloorDeltaUsd",
        "costFloorApplied",
    ] {
        old.as_object_mut().unwrap().remove(key);
        new.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(
        old, new,
        "shaped/reported/billable values must remain identical"
    );
}

#[test]
fn raw_usage_source_preserves_zero_before_non_stream_repair_and_shaping() {
    let route = test_route("claude-sonnet-4-6");
    let mut pool = zero_repair_pool();
    let projected = process_non_stream_response_usage_with_repair(
        Bytes::from_static(br#"{"type":"message","content":[{"type":"text","text":"hello"}],"usage":{"input_tokens":0,"output_tokens":25}}"#),
        Some(&route), None, std::iter::empty::<String>(),
        zero_usage_repair::ZeroUsageRepairContext::for_attempt(&route, &pool, None));
    let old = account_billing_from_capture(&route, &pool, projected.usage_capture.clone()).unwrap();
    pool.raw_usage_source = RawUsageSource::UpstreamLast;
    let new = account_billing_from_capture(&route, &pool, projected.usage_capture).unwrap();
    assert!(old.raw_usage.input_tokens > 0);
    assert_eq!(new.raw_usage.input_tokens, 0);
    assert_eq!(
        old.reported_usage.input_tokens,
        new.reported_usage.input_tokens
    );
    assert_eq!(old.billable_cost_usd, new.billable_cost_usd);
    assert_eq!(old.shaped_cost_usd, new.shaped_cost_usd);
}

#[test]
fn raw_usage_source_all_zero_stream_keeps_legacy_estimation_and_billable_cost() {
    let route = test_route("claude-sonnet-4-6");
    let mut pool = test_pool("https://example.com", true);
    let mut capture = ExternalUsageCapture::default();
    capture
        .upstream_usage
        .observe(&json!({"input_tokens":0,"output_tokens":0}));
    let capture = Arc::new(SyncMutex::new(capture));
    let mut results = Vec::new();
    for source in [RawUsageSource::LegacyMax, RawUsageSource::UpstreamLast] {
        pool.raw_usage_source = source;
        assert!(account_billing_from_capture_ref(&route, &pool, &capture).is_none());
        results
            .push(account_billing_from_stream_estimate(&route, &pool, &capture, None, 7).unwrap());
    }
    assert!(results[0].raw_cost_usd > 0.0);
    assert_eq!(results[1].raw_usage.input_tokens, 0);
    assert_eq!(results[1].raw_usage.output_tokens, 0);
    assert!(results[1].usage_estimated);
    let mut old = serde_json::to_value(&results[0]).unwrap();
    let mut new = serde_json::to_value(&results[1]).unwrap();
    for key in [
        "rawCostUsage",
        "rawUsageSource",
        "rawUsage",
        "rawCostUsd",
        "profitUsd",
        "costFloorDeltaUsd",
        "costFloorApplied",
    ] {
        old.as_object_mut().unwrap().remove(key);
        new.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(
        old, new,
        "missing-usage fallback must keep shaped/reported/billable values"
    );
}

#[test]
fn raw_usage_source_three_modes_separate_recorded_and_cost_usage_uniformly() {
    let route = test_route("claude-sonnet-4-6");
    let mut pool = test_pool("https://example.com", true);
    let legacy =
        cache_usage_from_any_value(&json!({"input_tokens":262393,"output_tokens":75})).unwrap();
    let mut upstream = UpstreamUsage::default();
    upstream.observe(&json!({"input_tokens":1,"output_tokens":75}));
    let capture = ExternalUsageCapture {
        raw: Some(legacy),
        shaped: Some(legacy),
        reported: Some(legacy),
        upstream_usage: upstream,
        ..Default::default()
    };
    let mut results = Vec::new();
    for mode in [
        RawUsageSource::LegacyMax,
        RawUsageSource::UpstreamLast,
        RawUsageSource::UpstreamLastMaxCost,
    ] {
        pool.raw_usage_source = mode;
        results.push(account_billing_from_capture(&route, &pool, capture.clone()).unwrap());
    }
    assert_eq!(results[0].raw_usage, results[0].raw_cost_usage);
    assert_eq!(results[1].raw_usage, results[1].raw_cost_usage);
    assert_eq!(results[2].raw_usage, results[1].raw_usage);
    assert_eq!(results[2].raw_cost_usage, results[0].raw_cost_usage);
    assert_eq!(results[2].raw_cost_usd, results[0].raw_cost_usd);
    assert_eq!(results[2].profit_usd, results[0].profit_usd);
    for billing in &results {
        assert_eq!(billing.billable_cost_usd, results[0].billable_cost_usd);
        assert_eq!(billing.shaped_usage, results[0].shaped_usage);
        let value = serde_json::to_value(billing).unwrap();
        assert!(value.get("rawUsage").is_some());
        assert!(value.get("rawCostUsage").is_some());
        let decoded: AccountBilling = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(&decoded, billing);
        let mut old = value;
        old.as_object_mut().unwrap().remove("rawCostUsage");
        let decoded: AccountBilling = serde_json::from_value(old).unwrap();
        assert_eq!(decoded.raw_cost_usage, decoded.raw_usage);
    }
}

#[test]
fn raw_usage_source_hybrid_all_zero_estimate_keeps_max_cost_and_final_record() {
    let route = test_route("claude-sonnet-4-6");
    let mut pool = test_pool("https://example.com", true);
    let mut capture = ExternalUsageCapture::default();
    capture
        .upstream_usage
        .observe(&json!({"input_tokens":0,"output_tokens":0}));
    let capture = Arc::new(SyncMutex::new(capture));
    let legacy = account_billing_from_stream_estimate(&route, &pool, &capture, None, 7).unwrap();
    pool.raw_usage_source = RawUsageSource::UpstreamLastMaxCost;
    let hybrid = account_billing_from_stream_estimate(&route, &pool, &capture, None, 7).unwrap();
    assert_eq!(hybrid.raw_usage.input_tokens, 0);
    assert_eq!(hybrid.raw_usage.output_tokens, 0);
    assert_eq!(hybrid.raw_cost_usage, legacy.raw_cost_usage);
    assert_eq!(hybrid.raw_cost_usd, legacy.raw_cost_usd);
    assert_eq!(hybrid.billable_cost_usd, legacy.billable_cost_usd);
}
