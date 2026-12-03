use super::*;

// ---- L2-20：与既有因子混合（瞬态失败降权 + 质量感知同时生效）----

// ---------------------------------------------------------------------------
// 提前提交首包（early_commit）模式
// ---------------------------------------------------------------------------

async fn create_early_commit_pool(
    postgres: &PostgresStore,
    name: &str,
    priority: i32,
    base_url: &str,
) -> Account {
    let mut request = create_pool_request(name, priority, true);
    request.base_url = base_url.to_string();
    request.max_concurrent_requests = 4;
    request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    request.pre_output_stream_retry_mode = StreamRetryMode::EarlyCommit;
    postgres.create_account(request).await.unwrap()
}

/// 只断言“事件前缀”：首个事件必须是 message_start，且它的 usage 全部为 0。
fn assert_single_zeroed_message_start(events: &[(String, serde_json::Value)], expected_id: &str) {
    let starts = downstream_events_named(events, "message_start");
    assert_eq!(
        starts.len(),
        1,
        "downstream must see exactly one message_start: {events:?}"
    );
    assert_eq!(
        events[0].0, "message_start",
        "message_start must come first"
    );
    let message = &starts[0]["message"];
    assert_eq!(message["id"], expected_id);
    let usage = message["usage"].as_object().expect("message_start usage");
    for (key, value) in usage {
        match value {
            serde_json::Value::Number(number) => {
                assert_eq!(number.as_i64(), Some(0), "usage.{key} must be zeroed");
            }
            serde_json::Value::Object(inner) => {
                for (inner_key, inner_value) in inner {
                    if let Some(number) = inner_value.as_i64() {
                        assert_eq!(number, 0, "usage.{key}.{inner_key} must be zeroed");
                    }
                }
            }
            _ => {}
        }
    }
}

fn external_sse_input_json_delta(partial_json: &str) -> String {
    external_sse_event(
        "content_block_delta",
        serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": partial_json}
        }),
    )
}

/// message_delta 只带 output_tokens（部分上游如此），用于验证输入侧补全。
fn external_sse_message_delta_output_only(output_tokens: i32) -> String {
    external_sse_event(
        "message_delta",
        serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"output_tokens": output_tokens}
        }),
    )
}

fn external_sse_message_start_with_cache(
    id: &str,
    input_tokens: i32,
    cache_read: i32,
    cache_creation: i32,
) -> String {
    external_sse_event(
        "message_start",
        serde_json::json!({
            "type": "message_start",
            "message": {
                "id": id,
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": "claude-sonnet-4-6",
                "stop_reason": null,
                "usage": {
                    "input_tokens": input_tokens,
                    "output_tokens": 1,
                    "cache_read_input_tokens": cache_read,
                    "cache_creation_input_tokens": cache_creation,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": cache_creation,
                        "ephemeral_1h_input_tokens": 0
                    }
                }
            }
        }),
    )
}

fn external_sse_thinking_delta(text: &str) -> String {
    external_sse_event(
        "content_block_delta",
        serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "thinking_delta", "thinking": text}
        }),
    )
}

fn external_sse_thinking_start() -> String {
    external_sse_event(
        "content_block_start",
        serde_json::json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "thinking", "thinking": "", "signature": ""}
        }),
    )
}

fn external_sse_tool_use_start(id: &str, name: &str) -> String {
    external_sse_event(
        "content_block_start",
        serde_json::json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}
        }),
    )
}

// ---- 平台化重构 R0：SSE 处理链对照（docs/platform-refactor/06-优化清单.md O6） ----

/// 对照用的上游事件序列：覆盖普通文本、thinking、工具调用、OpenAI 兼容分片、错误事件、
/// 零用量、带缓存的 usage、多行 data、CRLF 分隔与空事件。
fn sse_chain_comparison_streams() -> Vec<Vec<Vec<u8>>> {
    let text = vec![
        external_sse_message_start("msg_cmp", 120).into_bytes(),
        external_sse_ping().into_bytes(),
        external_sse_text_start().into_bytes(),
        external_sse_text_delta("hello world").into_bytes(),
        external_sse_text_stop().into_bytes(),
        external_sse_message_delta(120, 40).into_bytes(),
        external_sse_message_stop().into_bytes(),
    ];
    let thinking_and_tool = vec![
        external_sse_message_start("msg_cmp_tool", 300).into_bytes(),
        br#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}

"#
        .to_vec(),
        br#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"considering"}}

"#
        .to_vec(),
        br#"event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}}

"#
        .to_vec(),
        br#"event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"ls\"}"}}

"#
        .to_vec(),
        br#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"input_tokens":300,"output_tokens":55,"cache_read_input_tokens":4000,"cache_creation_input_tokens":800,"cache_creation":{"ephemeral_5m_input_tokens":800,"ephemeral_1h_input_tokens":0}}}

"#
        .to_vec(),
        external_sse_message_stop().into_bytes(),
    ];
    let zero_usage = vec![
        external_sse_message_start("msg_cmp_zero", 0).into_bytes(),
        external_sse_text_start().into_bytes(),
        external_sse_text_delta("zero usage reply").into_bytes(),
        external_sse_message_delta(0, 0).into_bytes(),
        external_sse_message_stop().into_bytes(),
    ];
    let error = vec![
        external_sse_message_start("msg_cmp_err", 50).into_bytes(),
        br#"event: error
data: {"type":"error","error":{"type":"overloaded_error","message":"upstream detail"}}

"#
        .to_vec(),
    ];
    let openai_like = vec![
        b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"\"}]}\n\n".to_vec(),
        b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\n".to_vec(),
        b"data: [DONE]\n\n".to_vec(),
    ];
    let crlf_multiline = vec![
        b"event: message_start\r\ndata: {\"type\":\"message_start\",\r\ndata: \"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":9,\"output_tokens\":0}}}\r\n\r\n".to_vec(),
        b"event: content_block_delta\r\ndata:{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\r\n\r\n".to_vec(),
        b": comment\n\n".to_vec(),
        b"\n\n".to_vec(),
    ];
    vec![
        text,
        thinking_and_tool,
        zero_usage,
        error,
        openai_like,
        crlf_multiline,
    ]
}

type SseChain = fn(
    &[u8],
    Option<&ExternalUsageProjectionContext>,
    Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    Option<&ExternalStreamErrorMask>,
    ExternalStreamProcessingPlan,
    Option<&mut ExternalAnthropicTranscriptState>,
    Option<&str>,
) -> Vec<u8>;

/// 用同一组配置分别跑两条处理链，返回每个事件的输出与最终采集状态的摘要。
fn run_sse_chain(
    chain: SseChain,
    events: &[Vec<u8>],
    with_projection: bool,
    with_transcript: bool,
    client_model: Option<&str>,
) -> (Vec<Vec<u8>>, String) {
    let previous_seed = fastrand::get_seed();
    fastrand::seed(7);
    let route = test_route("claude-sonnet-4-6");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = with_projection
        .then(|| projection_context(&route, &pool, 0))
        .flatten();
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
    let mask = ExternalStreamErrorMask {
        request_id: "req_cmp".to_string(),
        error_id: "req_01cmp".to_string(),
        pool_id: 1,
        pool_name: "pool-cmp".to_string(),
    };
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    let mut transcript =
        with_transcript.then(|| ExternalAnthropicTranscriptState::new(["Bash".to_string()]));
    let mut outputs = Vec::new();
    for event in events {
        outputs.push(chain(
            event,
            projection.as_ref(),
            Some(&capture),
            Some(&mask),
            plan,
            transcript.as_mut(),
            client_model,
        ));
    }
    if let Some(state) = transcript.as_mut() {
        outputs.push(state.finish());
    }
    fastrand::seed(previous_seed);
    let capture = capture.lock();
    let summary = format!(
        "raw={:?} shaped={:?} reported={:?} projected={} estimated_output={} stop={:?} upstream_model={:?} upstream_usage={:?}",
        capture.raw,
        capture.shaped,
        capture.reported,
        capture.projected,
        capture.estimated_output_tokens,
        capture.downstream_stop_reason,
        capture.upstream_response_model,
        capture.upstream_usage.snapshot(),
    );
    (outputs, summary)
}

/// 新处理链入口。R0 指向现有实现；R4 改为指向重写后的单次解析处理链。
fn current_sse_chain(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> Vec<u8> {
    process_sse_event_with_plan_and_transcript(
        event,
        projection,
        capture,
        stream_error_mask,
        plan,
        transcript_state,
        client_model,
    )
}

fn run_sse_diagnostic_comparison_chain(
    chain: SseChain,
    events: &[Vec<u8>],
    debug: (bool, bool),
    with_projection: bool,
    with_transcript: bool,
    with_zero_repair: bool,
    client_model: Option<&str>,
) -> (Vec<Vec<u8>>, Vec<serde_json::Value>) {
    let (usage_debug, wire_debug) = debug;
    let previous_seed = fastrand::get_seed();
    fastrand::seed(7);
    let mut route = test_route("claude-sonnet-4-6");
    payload_mut(&mut route).stream = true;
    refresh_test_route_derived_state(&mut route);
    let pool = zero_repair_pool();
    let projection = with_projection
        .then(|| projection_context(&route, &pool, 0))
        .flatten();
    let zero_usage_repair = with_zero_repair
        .then(|| {
            zero_usage_repair::ZeroUsageRepairContext::for_attempt(
                &route,
                &pool,
                projection.as_ref(),
            )
        })
        .flatten();
    let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
        zero_usage_repair,
        ..ExternalUsageCapture::default()
    }));
    let mask = ExternalStreamErrorMask {
        request_id: "req_diagnostics".to_string(),
        error_id: "req_01diagnostics".to_string(),
        pool_id: 1,
        pool_name: "pool-diagnostics".to_string(),
    };
    let mut plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    plan.usage_debug_enabled = usage_debug;
    plan.usage_debug_max_body_bytes = 17;
    plan.wire_debug_enabled = wire_debug;
    plan.wire_debug_max_body_bytes = 17;
    let mut transcript =
        with_transcript.then(|| ExternalAnthropicTranscriptState::new(["Bash".to_string()]));
    let mut outputs = Vec::new();
    let mut snapshots = Vec::new();
    for event in events {
        outputs.push(chain(
            event,
            projection.as_ref(),
            Some(&capture),
            Some(&mask),
            plan,
            transcript.as_mut(),
            client_model,
        ));
        let capture = capture.lock();
        snapshots.push(serde_json::json!({
            "requestInput": capture.request_input_tokens,
            "raw": account_usage_debug_cache_usage(capture.raw),
            "shaped": account_usage_debug_cache_usage(capture.shaped),
            "reported": account_usage_debug_cache_usage(capture.reported),
            "projected": capture.projected,
            "estimated": capture.usage_estimated,
            "estimateReason": capture.usage_estimate_reason,
            "outputEstimate": capture.estimated_output_tokens,
            "stopReason": capture.downstream_stop_reason,
            "model": capture.upstream_response_model,
            "upstreamUsage": account_usage_debug_cache_usage(capture.upstream_usage.snapshot()),
            "streamError": capture.stream_error_message,
            "rawError": capture.raw_upstream_error,
            "usageDebug": capture.debug_stream,
            "wireDebug": capture.wire_debug,
        }));
    }
    if let Some(state) = transcript.as_mut() {
        outputs.push(state.finish());
    }
    fastrand::seed(previous_seed);
    (outputs, snapshots)
}

#[test]
fn drain_sse_events_respects_processing_plan() {
    let event = br#"event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":100000,"output_tokens":1,"cache_creation_input_tokens":50000,"cache_read_input_tokens":0}}

"#;
    let route = test_route("claude-sonnet-4-5");
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    let projection = projection_context(&route, &pool, 0).expect("projection");

    let mut rewrite_buffer = event.to_vec();
    let rewritten = drain_sse_events(
        &mut rewrite_buffer,
        Some(&projection),
        None,
        None,
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );
    assert!(rewrite_buffer.is_empty());
    assert_ne!(rewritten, event);
    let rewritten_text = std::str::from_utf8(&rewritten).expect("rewritten utf8");
    assert!(!rewritten_text.contains(r#""input_tokens":100000"#));

    let mut passthrough_buffer = event.to_vec();
    let rewritten_capture_mode = drain_sse_events(
        &mut passthrough_buffer,
        Some(&projection),
        None,
        None,
        ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough),
    );
    assert!(passthrough_buffer.is_empty());
    assert_ne!(rewritten_capture_mode, event);
    let capture_text = std::str::from_utf8(&rewritten_capture_mode).expect("rewritten utf8");
    assert!(!capture_text.contains(r#""input_tokens":100000"#));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_mode_round_trips_through_postgres() {
    let Some((_manager, postgres)) = test_account_manager().await else {
        return;
    };
    let created = create_early_commit_pool(
        &postgres,
        "early-commit-round-trip",
        1,
        "http://127.0.0.1:9",
    )
    .await;
    assert_eq!(
        created.pre_output_stream_retry_mode,
        StreamRetryMode::EarlyCommit
    );
    let listed = postgres.list_accounts(false).await.unwrap();
    let loaded = listed
        .iter()
        .find(|pool| pool.id == created.id)
        .expect("created pool listed");
    assert_eq!(
        loaded.pre_output_stream_retry_mode,
        StreamRetryMode::EarlyCommit
    );
    let value = serde_json::to_value(loaded).unwrap();
    assert_eq!(value["preOutputStreamRetryMode"], "early_commit");

    // 混合模式不能把低优先级普通池误当成提前提交池：否则换池后会重复
    // message_start，且普通池的首输出超时语义也会被覆盖。
    let mut normal_request = create_pool_request("early-commit-normal", 10, true);
    normal_request.base_url = "http://127.0.0.1:9".to_string();
    normal_request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    normal_request.pre_output_stream_retry_mode = StreamRetryMode::Disabled;
    postgres.create_account(normal_request).await.unwrap();
    let (route, _recorder) =
        external_stream_route("req_early_commit_mixed_mode", "err_early_commit_mixed_mode");
    let pools = postgres.list_accounts(false).await.unwrap();
    assert!(!route_prefers_early_commit(
        &pools,
        &route,
        &AccountsConfig::default()
    ));

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn external_latency_trace_records_stream_markers_without_changing_first_output_semantics() {
    let trace = ExternalLatencyTraceState::default();
    let started_at = Instant::now() - Duration::from_millis(25);

    trace.mark_upstream_header(started_at);
    trace.mark_first_upstream_chunk(started_at);

    let text_start = Bytes::from_static(
            b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\"}}\n\n",
        );
    assert!(!external_stream_chunk_has_first_output(&text_start));

    let output = Bytes::from_static(
            b"event: ping\ndata: {}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
        );
    assert!(external_stream_chunk_has_first_output(&output));
    assert_eq!(count_external_stream_events_before_first_output(&output), 1);

    trace.mark_first_output(50, 1, 2);
    let snapshot = trace.snapshot().expect("latency trace snapshot");
    assert!(snapshot.upstream_header_ms.is_some());
    assert!(snapshot.first_upstream_chunk_ms.is_some());
    assert_eq!(snapshot.first_output_delta_ms, Some(50));
    assert_eq!(snapshot.chunks_before_first_output, Some(1));
    assert_eq!(snapshot.events_before_first_output, Some(2));
    assert!(snapshot.stream_gap_to_first_output_ms.is_some());
}

#[test]
fn account_pre_output_stream_retry_effective_mode_respects_overrides() {
    let mut config = AccountsConfig {
        stream_pre_output_retry_enabled: true,
        ..AccountsConfig::default()
    };
    let mut pool = test_pool("https://example.test/v1", true);

    pool.pre_output_stream_retry_mode = StreamRetryMode::Inherit;
    assert!(effective_account_pre_output_stream_retry_enabled(
        &pool, &config
    ));

    config.stream_pre_output_retry_enabled = false;
    assert!(!effective_account_pre_output_stream_retry_enabled(
        &pool, &config
    ));

    pool.pre_output_stream_retry_mode = StreamRetryMode::Enabled;
    assert!(effective_account_pre_output_stream_retry_enabled(
        &pool, &config
    ));

    config.stream_pre_output_retry_enabled = true;
    pool.pre_output_stream_retry_mode = StreamRetryMode::Disabled;
    assert!(!effective_account_pre_output_stream_retry_enabled(
        &pool, &config
    ));
}

#[test]
fn external_stream_request_timeout_zero_does_not_inherit_non_stream_timeout() {
    let config = AccountsConfig {
        request_timeout_secs: 2,
        stream_request_timeout_secs: 0,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    payload_mut(&mut route).stream = true;
    refresh_test_route_derived_state(&mut route);
    let dispatch_deadline = external_dispatch_deadline(&route, &config);

    assert!(
        dispatch_deadline.is_some(),
        "overall stream dispatch capacity wait still has a bounded deadline"
    );
    assert_eq!(
        external_request_send_timeout(&route, &config),
        None,
        "stream request_timeout=0 must keep long stream semantics and rely on idle timeout"
    );
}

#[test]
fn stream_processing_plan_inherits_global_and_allows_pool_override() {
    let config = AccountsConfig {
        stream_response_mode: StreamResponseMode::EventPassthrough,
        ..AccountsConfig::default()
    };

    let inherited = test_pool("http://pool.example.com", false);
    assert_eq!(
        ExternalStreamProcessingPlan::for_pool(&inherited, &config).response_mode,
        StreamResponseMode::EventPassthrough
    );

    let mut overridden = inherited.clone();
    overridden.stream_response_mode = Some(StreamResponseMode::EventPassthrough);
    let plan = ExternalStreamProcessingPlan::for_pool(&overridden, &config);
    assert_eq!(plan.response_mode, StreamResponseMode::EventPassthrough);
    assert!(plan.capture_usage);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_backfills_input_usage_missing_from_message_delta() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start_with_cache(
            "msg_backfill",
            1_234,
            50_000,
            700,
        )),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("hello")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta_output_only(42)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    create_early_commit_pool(&postgres, "early-commit-backfill", 1, &upstream.base_url).await;

    let request_id = "req_early_commit_backfill";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_backfill");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    assert_single_zeroed_message_start(&events, "msg_backfill");
    let delta = downstream_events_named(&events, "message_delta")[0];
    assert_eq!(delta["usage"]["output_tokens"], 42);
    assert_eq!(delta["usage"]["input_tokens"], 1_234);
    assert_eq!(delta["usage"]["cache_read_input_tokens"], 50_000);
    assert_eq!(delta["usage"]["cache_creation_input_tokens"], 700);
    assert_eq!(
        delta["usage"]["cache_creation"]["ephemeral_5m_input_tokens"],
        700
    );

    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);

    postgres.drop_test_schema().await.unwrap();
}

/// 下游读到 message_stop 就关连接（sub2api 账号测试、部分 SDK 的行为）：这是一次完整的响应，
/// 必须按成功落账并保留 usage，不能因为比上游 EOF 早一步而记成客户端断开。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_stream_client_closing_after_message_stop_records_success() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // 上游发完 message_stop 后把连接挂住很久，模拟 chunked 终止块/EOF 迟到。
    let mut steps = external_stream_success_steps("msg_close_after_stop", "done", 321, 42);
    steps.push(ExternalStreamFakeStep::delay(Duration::from_secs(30)));
    let upstream = ExternalStreamFakeServer::start(steps).await;
    create_messages_pool(&postgres, "close-after-stop", 1, &upstream.base_url).await;

    let request_id = "req_close_after_stop";
    let (route, recorder) = external_stream_route(request_id, "err_close_after_stop");
    let mut config = external_stream_config_for_test();
    config.stream_idle_timeout_secs = 30;
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("stream response headers")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => panic!("unexpected error: {error:?}"),
    };
    assert_eq!(response.status(), StatusCode::OK);

    let mut stream = response.into_body().into_data_stream();
    let mut body = Vec::new();
    loop {
        let chunk = timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("chunk before message_stop")
            .expect("stream must not end before message_stop")
            .expect("chunk ok");
        body.extend_from_slice(&chunk);
        if String::from_utf8_lossy(&body).contains("message_stop") {
            break;
        }
    }
    // 像 Go 的 resp.Body.Close() 一样：读到 message_stop 立即丢掉连接，不等 EOF。
    drop(stream);

    let record = timeout(
        Duration::from_secs(5),
        wait_for_usage_record(&recorder, request_id),
    )
    .await
    .expect("dropping the body after message_stop must settle the record promptly");
    assert_eq!(record.status, UsageRecordStatus::Success, "{record:?}");
    assert_eq!(record.error_type, None);
    assert_eq!(
        record.output_tokens, 42,
        "usage must survive the early close"
    );
    assert_eq!(record.external_attempts.len(), 1);
    assert_eq!(record.external_attempts[0].action, "success");

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_client_disconnect_stops_failover_and_records_client_dropped() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let stalled = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_stalled", 10)),
        ExternalStreamFakeStep::delay(Duration::from_secs(30)),
    ])
    .await;
    let backup = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_should_not_run",
        "should-not-run",
        1,
        1,
    ))
    .await;
    create_early_commit_pool(&postgres, "early-commit-stalled", 1, &stalled.base_url).await;
    create_early_commit_pool(&postgres, "early-commit-unused", 10, &backup.base_url).await;

    let request_id = "req_early_commit_client_gone";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_client_gone");
    let mut config = early_commit_config_for_test();
    config.stream_idle_timeout_secs = 30;
    let response = forward_early_commit(&manager, config, route).await;
    let mut stream = response.into_body().into_data_stream();
    let first = timeout(Duration::from_secs(3), stream.next())
        .await
        .expect("message_start")
        .expect("chunk")
        .expect("chunk ok");
    assert!(String::from_utf8_lossy(&first).contains("msg_stalled"));
    drop(stream);

    let record = timeout(
        Duration::from_secs(5),
        wait_for_usage_record(&recorder, request_id),
    )
    .await
    .expect("client drop must end the background attempt promptly");
    assert_eq!(record.status, UsageRecordStatus::ClientDropped);
    assert_eq!(record.error_type.as_deref(), Some("client_dropped"));
    assert_eq!(record.external_attempts.len(), 1);
    assert_eq!(record.external_attempts[0].action, "client_dropped");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(backup.snapshot(), 0, "no failover after the client is gone");

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn early_commit_concurrent_requests_keep_their_streams_separate() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut steps = vec![ExternalStreamFakeStep::chunk(external_sse_message_start(
        "msg_shared",
        50,
    ))];
    steps.push(ExternalStreamFakeStep::delay(Duration::from_millis(200)));
    steps.extend(
        external_stream_success_steps("msg_unused", "shared-ok", 50, 3)
            .into_iter()
            .skip(1),
    );
    let upstream = ExternalStreamFakeServer::start(steps).await;
    let mut request = create_pool_request("early-commit-concurrent", 1, true);
    request.base_url = upstream.base_url.clone();
    request.max_concurrent_requests = 16;
    request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    request.pre_output_stream_retry_mode = StreamRetryMode::EarlyCommit;
    postgres.create_account(request).await.unwrap();

    let mut tasks = Vec::new();
    let mut recorders = Vec::new();
    for index in 0..8 {
        let request_id = format!("req_early_commit_concurrent_{index}");
        let (route, recorder) =
            external_stream_route(request_id.clone(), format!("err_concurrent_{index}"));
        recorders.push((request_id, recorder));
        let manager = manager.clone();
        tasks.push(tokio::spawn(async move {
            let response =
                forward_early_commit(&manager, early_commit_config_for_test(), route).await;
            read_response_body_text_allow_error(response).await
        }));
    }
    for task in tasks {
        let (body, stream_error) = task.await.unwrap();
        assert_eq!(stream_error, None);
        let events = parse_downstream_sse(&body);
        assert_single_zeroed_message_start(&events, "msg_shared");
        assert!(body.contains("shared-ok"), "{body}");
        assert_eq!(downstream_events_named(&events, "message_stop").len(), 1);
    }
    for (request_id, recorder) in recorders {
        let record = wait_for_usage_record(&recorder, &request_id).await;
        assert_eq!(record.status, UsageRecordStatus::Success);
    }
    assert_eq!(upstream.snapshot(), 8);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_does_not_change_non_stream_requests() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start_with_status(
        StatusCode::BAD_GATEWAY,
        vec![ExternalStreamFakeStep::chunk(
            r#"{"type":"error","error":{"type":"upstream_error","message":"bad gateway"}}"#,
        )],
    )
    .await;
    create_early_commit_pool(&postgres, "early-commit-non-stream", 1, &failing.base_url).await;

    let request_id = "req_early_commit_non_stream";
    let (mut route, _recorder) = external_stream_route(request_id, "err_early_commit_non_stream");
    payload_mut(&mut route).stream = false;
    refresh_test_route_derived_state(&mut route);
    let outcome = timeout(
        Duration::from_secs(10),
        manager.forward_with_failover_result(early_commit_config_for_test(), route),
    )
    .await
    .expect("non-stream dispatch must finish");
    assert!(
        matches!(outcome, AccountForwardOutcome::FinalError(_)),
        "a non-stream request must still return the upstream error status"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_does_not_replay_after_content_was_forwarded() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let partial = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_partial", 10)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("partial-content")),
        ExternalStreamFakeStep::chunk(external_sse_error("mid-stream failure")),
    ])
    .await;
    let backup = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_should_not_replay",
        "should-not-replay",
        1,
        1,
    ))
    .await;
    create_early_commit_pool(&postgres, "early-commit-partial", 1, &partial.base_url).await;
    create_early_commit_pool(&postgres, "early-commit-no-replay", 10, &backup.base_url).await;
    let request_id = "req_early_commit_mid_stream";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_mid_stream");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let (body, _stream_error) = read_response_body_text_allow_error(response).await;
    let events = parse_downstream_sse(&body);
    assert_single_zeroed_message_start(&events, "msg_partial");
    assert!(body.contains("partial-content"), "{body}");
    assert!(!body.contains("should-not-replay"), "{body}");
    assert!(!body.contains("mid-stream failure"));
    // 提交内容后出错仍按原有语义以 error 事件结束，不计费。
    assert_eq!(events.last().unwrap().0, "error", "{body}");
    assert_eq!(backup.snapshot(), 0);
    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_ne!(record.status, UsageRecordStatus::Success);
    assert!(record.account_billing.is_none());
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_ends_with_error_event_and_no_billable_usage_when_all_pools_fail() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing_a = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start_with_cache(
            "msg_fail_a",
            9_999,
            88_888,
            777,
        )),
        ExternalStreamFakeStep::chunk(external_sse_error("raw failure a")),
    ])
    .await;
    let failing_b = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start_with_cache(
            "msg_fail_b",
            9_999,
            88_888,
            777,
        )),
        ExternalStreamFakeStep::chunk(external_sse_error("raw failure b")),
    ])
    .await;
    create_early_commit_pool(&postgres, "early-commit-fail-a", 1, &failing_a.base_url).await;
    create_early_commit_pool(&postgres, "early-commit-fail-b", 1, &failing_b.base_url).await;

    let request_id = "req_early_commit_all_fail";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_all_fail");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    assert_eq!(response.status(), StatusCode::OK);
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(
        stream_error, None,
        "the stream must end cleanly with an error event"
    );
    let events = parse_downstream_sse(&body);
    let start_id = downstream_events_named(&events, "message_start")[0]["message"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_single_zeroed_message_start(&events, &start_id);
    // 下游看不到任何非零的用量：不能被按 message_start 的输入 token 计费。
    assert!(!body.contains("9999"), "{body}");
    assert!(!body.contains("88888"), "{body}");
    assert!(downstream_events_named(&events, "message_delta").is_empty());
    assert!(downstream_events_named(&events, "message_stop").is_empty());
    let errors = downstream_events_named(&events, "error");
    assert_eq!(errors.len(), 1, "{body}");
    assert_eq!(
        events.last().unwrap().0,
        "error",
        "error must be the last event"
    );
    assert_eq!(errors[0]["error"]["type"], "api_error");
    assert!(
        errors[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("err_early_commit_all_fail")
    );
    assert!(!body.contains("raw failure"));
    assert_eq!(failing_a.snapshot() + failing_b.snapshot(), 2);

    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Error);
    assert_eq!(record.output_tokens, 0);
    assert_eq!(record.cache_read_input_tokens, 0);
    assert_eq!(record.estimated_cost_usd, 0.0);
    assert!(record.account_billing.is_none());

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_error_in_the_same_chunk_as_message_start_still_fails_over() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // message_start 与 error 落在同一次读取里：这次尝试可能连 message_start 都没发出去。
    let same_chunk = ExternalStreamFakeServer::start(vec![ExternalStreamFakeStep::chunk(format!(
        "{}{}",
        external_sse_message_start("msg_same_chunk", 10),
        external_sse_error("same chunk failure")
    ))])
    .await;
    let healthy = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_after_same_chunk",
        "served-after-same-chunk",
        12,
        2,
    ))
    .await;
    create_early_commit_pool(
        &postgres,
        "early-commit-same-chunk",
        1,
        &same_chunk.base_url,
    )
    .await;
    create_early_commit_pool(&postgres, "early-commit-same-ok", 10, &healthy.base_url).await;
    let request_id = "req_early_commit_same_chunk";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_same_chunk");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    // message_start 先于 error 处理，所以下游拿到的是第一次尝试的 message_start。
    assert_single_zeroed_message_start(&events, "msg_same_chunk");
    assert!(!body.contains("msg_after_same_chunk"), "{body}");
    assert!(body.contains("served-after-same-chunk"), "{body}");
    assert!(!body.contains("same chunk failure"));
    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 2);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_fails_over_after_message_start_and_downstream_sees_one_message() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start_with_cache(
            "msg_first",
            111,
            5_000,
            300,
        )),
        ExternalStreamFakeStep::chunk(external_sse_ping()),
        ExternalStreamFakeStep::chunk(external_sse_error("raw first attempt secret")),
    ])
    .await;
    let succeeding = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start_with_cache(
            "msg_second",
            222,
            6_000,
            400,
        )),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("ok-after-failover")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta(222, 7)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    let pool_a = create_early_commit_pool(&postgres, "early-commit-a", 1, &failing.base_url).await;
    let pool_b =
        create_early_commit_pool(&postgres, "early-commit-b", 10, &succeeding.base_url).await;

    let request_id = "req_early_commit_failover";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_failover");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    // 失败池优先级更高，先被选中：下游看到的是第一次尝试的 message_start（usage 清零），
    // 第二次尝试的 message_start 被丢弃。
    assert_single_zeroed_message_start(&events, "msg_first");
    assert!(!body.contains("msg_second"), "{body}");
    assert!(body.contains("ok-after-failover"), "{body}");
    assert!(!body.contains("raw first attempt secret"));
    assert!(
        downstream_events_named(&events, "error").is_empty(),
        "{body}"
    );
    assert_eq!(downstream_events_named(&events, "message_stop").len(), 1);
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 1);

    // message_delta 带上了第二次尝试的真实输入侧用量（第一次的 cache 值不能混进来）。
    let delta = downstream_events_named(&events, "message_delta")[0];
    assert_eq!(delta["usage"]["input_tokens"], 222);
    assert_eq!(delta["usage"]["output_tokens"], 7);
    assert_eq!(delta["usage"]["cache_read_input_tokens"], 6_000);
    assert_eq!(delta["usage"]["cache_creation_input_tokens"], 400);

    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 2);
    assert_eq!(record.external_attempts[0].action, "retry_next");
    assert_eq!(
        record.external_attempts[0].error_type.as_deref(),
        Some("protocol_error")
    );
    assert_eq!(record.external_attempts[1].action, "success");
    assert_eq!(record.external_attempts[0].pool_id, pool_a.id);
    assert_eq!(record.account_id, Some(pool_b.id));
    let billing = record.account_billing.as_ref().expect("billing");
    assert_eq!(billing.raw_usage.input_tokens, 222);
    assert_eq!(billing.raw_usage.output_tokens, 7);
    let trace = record.latency_trace.as_ref().expect("latency trace");
    let first_byte = trace
        .downstream_first_byte_ms
        .expect("downstream first byte");
    let first_output = trace.first_output_delta_ms.expect("first output");
    assert!(
        first_byte <= first_output,
        "message_start must reach downstream before the first content ({first_byte} > {first_output})"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_fails_over_on_read_error_eof_and_idle_before_first_content() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let read_error = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_read_error", 10)),
        ExternalStreamFakeStep::error("connection reset"),
    ])
    .await;
    let eof = ExternalStreamFakeServer::start(vec![ExternalStreamFakeStep::chunk(
        external_sse_message_start("msg_eof", 10),
    )])
    .await;
    let idle = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_idle", 10)),
        ExternalStreamFakeStep::delay(Duration::from_secs(30)),
    ])
    .await;
    let healthy = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_healthy",
        "served-by-healthy",
        55,
        6,
    ))
    .await;
    create_early_commit_pool(
        &postgres,
        "early-commit-read-error",
        1,
        &read_error.base_url,
    )
    .await;
    create_early_commit_pool(&postgres, "early-commit-eof", 2, &eof.base_url).await;
    create_early_commit_pool(&postgres, "early-commit-idle", 3, &idle.base_url).await;
    create_early_commit_pool(&postgres, "early-commit-healthy", 4, &healthy.base_url).await;

    let request_id = "req_early_commit_transport_failures";
    let (mut route, recorder) = external_stream_route(request_id, "err_early_commit_transport");
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(6)));
    let mut config = early_commit_config_for_test();
    config.retry_max_attempts = 5;
    config.stream_idle_timeout_secs = 1;
    let response = forward_early_commit(&manager, config, route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    // 哪次失败尝试的 message_start 先到下游取决于读取时序（错误可能和 message_start 落在同一次
    // 读取里，那次尝试在发出 message_start 前就失败）；不变的是：只有一个、已清零、来自失败的尝试。
    let start_id = downstream_events_named(&events, "message_start")[0]["message"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        ["msg_read_error", "msg_eof", "msg_idle"].contains(&start_id.as_str()),
        "{start_id}"
    );
    assert_single_zeroed_message_start(&events, &start_id);
    assert!(body.contains("served-by-healthy"), "{body}");
    for other in ["msg_read_error", "msg_eof", "msg_idle"] {
        if other != start_id {
            assert!(
                !body.contains(other),
                "only one message_start may reach downstream: {body}"
            );
        }
    }
    assert!(
        !body.contains("msg_healthy"),
        "retry message_start must be dropped"
    );
    assert_eq!(read_error.snapshot(), 1);
    assert_eq!(eof.snapshot(), 1);
    assert_eq!(idle.snapshot(), 1);
    assert_eq!(healthy.snapshot(), 1);

    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 4);
    assert!(
        record.external_attempts[..3]
            .iter()
            .all(|attempt| attempt.action == "retry_next"),
        "{:?}",
        record.external_attempts
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_is_not_used_when_the_top_priority_pools_are_mixed() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let early = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_mixed_early", 10)),
        ExternalStreamFakeStep::chunk(external_sse_error("mixed early failure")),
    ])
    .await;
    let normal = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_mixed_normal", 10)),
        ExternalStreamFakeStep::chunk(external_sse_error("mixed normal failure")),
    ])
    .await;
    create_early_commit_pool(&postgres, "mixed-early", 1, &early.base_url).await;
    create_messages_pool(&postgres, "mixed-normal", 1, &normal.base_url).await;

    let request_id = "req_early_commit_mixed";
    let (route, _recorder) = external_stream_route(request_id, "err_early_commit_mixed");
    let outcome = timeout(
        Duration::from_secs(10),
        manager.forward_with_failover_result(early_commit_config_for_test(), route),
    )
    .await
    .expect("mixed dispatch must finish");
    // 普通语义：首个内容前全部失败时返回最终错误（502），而不是已提交的 200 流。
    match outcome {
        AccountForwardOutcome::FinalError(error) => {
            assert_eq!(error.route_error_type, "protocol_error");
        }
        AccountForwardOutcome::Response(response) => {
            panic!(
                "mixed priority pools must keep the buffered semantics, got {}",
                response.status()
            );
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_keeps_http_error_when_every_pool_fails_before_headers() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let bad_gateway_a = ExternalStreamFakeServer::start_with_status(
        StatusCode::BAD_GATEWAY,
        vec![ExternalStreamFakeStep::chunk(
            r#"{"type":"error","error":{"type":"upstream_error","message":"bad gateway a"}}"#,
        )],
    )
    .await;
    let bad_gateway_b = ExternalStreamFakeServer::start_with_status(
        StatusCode::SERVICE_UNAVAILABLE,
        vec![ExternalStreamFakeStep::chunk(
            r#"{"type":"error","error":{"type":"upstream_error","message":"bad gateway b"}}"#,
        )],
    )
    .await;
    create_early_commit_pool(
        &postgres,
        "early-commit-http-fail-a",
        1,
        &bad_gateway_a.base_url,
    )
    .await;
    create_early_commit_pool(
        &postgres,
        "early-commit-http-fail-b",
        2,
        &bad_gateway_b.base_url,
    )
    .await;

    let request_id = "req_early_commit_http_fail";
    let (route, _recorder) = external_stream_route(request_id, "err_early_commit_http_fail");
    let outcome = timeout(
        Duration::from_secs(10),
        manager.forward_with_failover_result(early_commit_config_for_test(), route),
    )
    .await
    .expect("early-commit HTTP failure must finish");
    let AccountForwardOutcome::FinalError(error) = outcome else {
        panic!("all pre-header failures must remain an HTTP error");
    };
    assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error.attempts.len(), 2);
    assert_eq!(bad_gateway_a.snapshot() + bad_gateway_b.snapshot(), 2);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_keeps_waiting_past_first_output_timeout_with_pings() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // 首个内容在 2.5 秒后才出现，超过配置的 1 秒首个输出超时；上游期间只发 ping。
    let slow = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_slow", 321)),
        ExternalStreamFakeStep::delay(Duration::from_millis(1_200)),
        ExternalStreamFakeStep::chunk(external_sse_ping()),
        ExternalStreamFakeStep::delay(Duration::from_millis(1_300)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("slow-but-healthy")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta(321, 3)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    let backup = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_backup",
        "should-not-run",
        1,
        1,
    ))
    .await;
    create_early_commit_pool(&postgres, "early-commit-slow", 1, &slow.base_url).await;
    create_early_commit_pool(&postgres, "early-commit-backup", 10, &backup.base_url).await;

    let request_id = "req_early_commit_slow_first_output";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_slow");
    let started = Instant::now();
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let mut stream = response.into_body().into_data_stream();
    let first_chunk = timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("message_start must reach downstream quickly")
        .expect("first chunk")
        .expect("first chunk ok");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "message_start must not wait for the first content"
    );
    assert!(String::from_utf8_lossy(&first_chunk).contains("msg_slow"));
    let mut body = String::from_utf8_lossy(&first_chunk).into_owned();
    while let Some(chunk) = stream.next().await {
        body.push_str(&String::from_utf8_lossy(&chunk.expect("chunk")));
    }
    let events = parse_downstream_sse(&body);
    assert_single_zeroed_message_start(&events, "msg_slow");
    assert!(body.contains("slow-but-healthy"), "{body}");
    assert!(
        !downstream_events_named(&events, "ping").is_empty(),
        "downstream must receive keepalive pings during the silent gap"
    );
    assert!(
        downstream_events_named(&events, "error").is_empty(),
        "{body}"
    );
    assert_eq!(slow.snapshot(), 1);
    assert_eq!(
        backup.snapshot(),
        0,
        "a slow but healthy attempt must not be abandoned"
    );

    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 1);
    // message_delta 自带完整输入侧字段时原样保留。
    let delta = downstream_events_named(&events, "message_delta")[0];
    assert_eq!(delta["usage"]["input_tokens"], 321);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_streams_thinking_and_tool_use_after_message_start() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let thinking = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_thinking", 30)),
        ExternalStreamFakeStep::delay(Duration::from_millis(300)),
        ExternalStreamFakeStep::chunk(external_sse_thinking_start()),
        ExternalStreamFakeStep::chunk(external_sse_thinking_delta("let me think")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta(30, 5)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    create_early_commit_pool(&postgres, "early-commit-thinking", 1, &thinking.base_url).await;
    let request_id = "req_early_commit_thinking";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_thinking");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    assert_single_zeroed_message_start(&events, "msg_thinking");
    assert!(body.contains("let me think"), "{body}");
    assert_eq!(events[1].0, "content_block_start", "{body}");
    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    postgres.drop_test_schema().await.unwrap();

    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let tool = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_tool", 40)),
        ExternalStreamFakeStep::chunk(external_sse_tool_use_start("toolu_1", "Read")),
        ExternalStreamFakeStep::chunk(external_sse_input_json_delta("{\"file_path\":\"/a\"}")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_event(
            "message_delta",
            serde_json::json!({
                "type": "message_delta",
                "delta": {"stop_reason": "tool_use", "stop_sequence": null},
                "usage": {"input_tokens": 40, "output_tokens": 9}
            }),
        )),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    create_early_commit_pool(&postgres, "early-commit-tool", 1, &tool.base_url).await;
    let request_id = "req_early_commit_tool";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_tool");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    assert_single_zeroed_message_start(&events, "msg_tool");
    assert!(body.contains("toolu_1"), "{body}");
    assert!(body.contains("file_path"), "{body}");
    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.downstream_stop_reason.as_deref(), Some("tool_use"));
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_upstream_status_error_before_headers_still_fails_over() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let bad_gateway = ExternalStreamFakeServer::start_with_status(
        StatusCode::BAD_GATEWAY,
        vec![ExternalStreamFakeStep::chunk(
            r#"{"type":"error","error":{"type":"upstream_error","message":"Upstream service temporarily unavailable"}}"#,
        )],
    )
    .await;
    let healthy = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_after_502",
        "served-after-502",
        77,
        4,
    ))
    .await;
    create_early_commit_pool(&postgres, "early-commit-502", 1, &bad_gateway.base_url).await;
    create_early_commit_pool(&postgres, "early-commit-ok", 10, &healthy.base_url).await;

    let request_id = "req_early_commit_502";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_502");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    assert_eq!(response.status(), StatusCode::OK);
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    assert_single_zeroed_message_start(&events, "msg_after_502");
    assert!(body.contains("served-after-502"), "{body}");
    assert!(
        downstream_events_named(&events, "error").is_empty(),
        "{body}"
    );
    assert_eq!(bad_gateway.snapshot(), 1);
    assert_eq!(healthy.snapshot(), 1);

    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 2);
    assert_eq!(record.external_attempts[0].status, Some(502));

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_with_current_path_usage_projection_still_zeroes_message_start() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start_with_cache(
            "msg_projected",
            2_000,
            30_000,
            500,
        )),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("projected-ok")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta_output_only(15)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    let mut request = create_pool_request("early-commit-projected", 1, true);
    request.base_url = upstream.base_url.clone();
    request.max_concurrent_requests = 4;
    request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    request.pre_output_stream_retry_mode = StreamRetryMode::EarlyCommit;
    request.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    postgres.create_account(request).await.unwrap();

    let request_id = "req_early_commit_projected";
    let (route, recorder) = external_stream_route(request_id, "err_early_commit_projected");
    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let events = parse_downstream_sse(&body);
    assert_single_zeroed_message_start(&events, "msg_projected");
    assert!(body.contains("projected-ok"), "{body}");
    // 投影后的 message_delta 必须带非零输入：下游按它计费。
    let delta = downstream_events_named(&events, "message_delta")[0];
    let delta_input = delta["usage"]["input_tokens"].as_i64().unwrap_or(0)
        + delta["usage"]["cache_read_input_tokens"]
            .as_i64()
            .unwrap_or(0)
        + delta["usage"]["cache_creation_input_tokens"]
            .as_i64()
            .unwrap_or(0);
    assert!(
        delta_input > 0,
        "message_delta must carry the billable input: {delta}"
    );
    assert!(
        delta["usage"]["output_tokens"].as_i64().unwrap_or(0) >= 15,
        "{delta}"
    );
    let record = wait_for_usage_record(&recorder, request_id).await;
    assert_eq!(record.status, UsageRecordStatus::Success);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_first_output_timeout_fails_over_a_pool_that_stalls_after_message_start() {
    // Production 2026-10-21: an account sent message_start and then nothing for minutes;
    // the hold window committed it and the request could no longer fail over.
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let stalling = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_stall", 111)),
        ExternalStreamFakeStep::chunk(external_sse_ping()),
        ExternalStreamFakeStep::delay(Duration::from_secs(6)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
    ])
    .await;
    let healthy = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_after_stall",
        "from-healthy-pool",
        222,
        6,
    ))
    .await;
    create_messages_pool(&postgres, "first-output-stalling", 1, &stalling.base_url).await;
    create_messages_pool(&postgres, "first-output-healthy", 10, &healthy.base_url).await;

    let request_id = "req_first_output_timeout";
    let (mut route, recorder) = external_stream_route(request_id, "err_first_output_timeout");
    route.stream_pre_output_hold = Some(Duration::from_millis(300));
    let mut config = external_stream_config_for_test();
    config.stream_idle_timeout_secs = 30;
    config.stream_first_output_timeout_secs = 2;
    let response = match timeout(
        Duration::from_secs(10),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("first-output timeout must end the stalled attempt")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("a pool with no first output must fail over: {error:?}")
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("from-healthy-pool"), "{body}");
    assert!(
        !body.contains("msg_stall"),
        "the stalled pool's message_start must not be committed or leak"
    );
    assert_eq!(stalling.snapshot(), 1);
    assert_eq!(healthy.snapshot(), 1);
    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 2);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_error_after_content_start_does_not_replay_request() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_post_commit_a", 111)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_error("raw post-commit secret")),
    ])
    .await;
    let succeeding = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_post_commit_b",
        "should-not-replay",
        222,
        9,
    ))
    .await;
    create_messages_pool(&postgres, "stream-post-commit-a", 1, &failing.base_url).await;
    create_messages_pool(&postgres, "stream-post-commit-b", 10, &succeeding.base_url).await;

    let request_id = "req_stream_post_commit_error_no_replay";
    let (route, recorder) = external_stream_route(request_id, "err_stream_post_commit_error");
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("post-commit stream should return original response")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("post-commit stream error must not become pre-response failover: {error:?}")
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("msg_post_commit_a"));
    assert!(body.contains("content_block_start"));
    assert!(body.contains(envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE));
    assert!(!body.contains("raw post-commit secret"));
    assert!(!body.contains("should-not-replay"));
    assert!(!body.contains("msg_post_commit_b"));
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 0);

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::StreamError);
    assert_eq!(record.error_type.as_deref(), Some("stream_error"));
    assert_eq!(record.external_attempts.len(), 1);
    // 流式出错的记录没有计费明细，上游返回的模型仍从采集状态记下。
    assert_eq!(
        record.upstream_response_model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(record.external_attempts[0].action, "success");
    assert_eq!(
        record.external_attempts[0].pool_name,
        "stream-post-commit-a"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_read_error_after_content_start_ends_with_overloaded_error_event() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_post_output_read", 111)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("partial")),
        // 给 Hyper 留出冲刷前缀的机会，避免同次 poll 的 body Err 丢弃尚未发出的内容。
        ExternalStreamFakeStep::delay(Duration::from_millis(100)),
        ExternalStreamFakeStep::error("socket reset"),
    ])
    .await;
    let succeeding = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_post_output_read_backup",
        "should-not-replay",
        222,
        9,
    ))
    .await;
    create_messages_pool(&postgres, "post-output-read-a", 1, &failing.base_url).await;
    create_messages_pool(&postgres, "post-output-read-b", 10, &succeeding.base_url).await;

    let request_id = "req_stream_post_output_read";
    let error_id = "err_stream_post_output_read";
    let (route, recorder) = external_stream_route(request_id, error_id);
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("post-output read error should return the original response")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("post-output read error must not fail over: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("partial"));
    assert!(!body.contains("socket reset"));
    assert!(!body.contains("external stream read error"));
    assert!(!body.contains("should-not-replay"));
    let events = parse_downstream_sse(&body);
    let (name, event) = events.last().expect("terminal error event");
    assert_eq!(name, "error");
    assert_eq!(event["type"], "error");
    assert_eq!(event["error"]["type"], "overloaded_error");
    assert_eq!(event["request_id"], request_id);
    assert_eq!(
        event["error"]["message"],
        envelope::public_message_with_error_id(
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
            error_id
        )
    );
    assert!(!events.iter().any(|(name, _)| name == "message_stop"));
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 0);

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::StreamError);
    assert!(record.account_billing.is_none());

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_idle_timeout_after_content_start_ends_with_overloaded_error_event() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_post_output_idle", 111)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("partial")),
        ExternalStreamFakeStep::delay(Duration::from_millis(1_500)),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("late")),
    ])
    .await;
    let succeeding = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_post_output_idle_backup",
        "should-not-replay",
        222,
        9,
    ))
    .await;
    create_messages_pool(&postgres, "post-output-idle-a", 1, &failing.base_url).await;
    create_messages_pool(&postgres, "post-output-idle-b", 10, &succeeding.base_url).await;

    let request_id = "req_stream_post_output_idle";
    let error_id = "err_stream_post_output_idle";
    let (route, recorder) = external_stream_route(request_id, error_id);
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("post-output idle timeout should return the original response")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("post-output idle timeout must not fail over: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("partial"));
    assert!(!body.contains("late"));
    assert!(!body.contains("idle timeout"));
    assert!(!body.contains("should-not-replay"));
    let events = parse_downstream_sse(&body);
    let (name, event) = events.last().expect("terminal error event");
    assert_eq!(name, "error");
    assert_eq!(event["type"], "error");
    assert_eq!(event["error"]["type"], "overloaded_error");
    assert_eq!(event["request_id"], request_id);
    assert_eq!(
        event["error"]["message"],
        envelope::public_message_with_error_id(
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
            error_id
        )
    );
    assert!(!events.iter().any(|(name, _)| name == "message_stop"));
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 0);

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::StreamError);
    assert!(record.account_billing.is_none());

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_eof_after_content_start_without_message_stop_is_not_an_error_event() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_post_output_eof", 111)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("partial")),
    ])
    .await;
    create_messages_pool(&postgres, "post-output-eof", 1, &upstream.base_url).await;

    let (route, _recorder) =
        external_stream_route("req_stream_post_output_eof", "err_stream_post_output_eof");
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("post-output EOF should return the original response")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("post-output EOF must remain a clean end: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("partial"));
    let events = parse_downstream_sse(&body);
    assert!(!events.iter().any(|(name, _)| name == "error"));
    assert!(!events.iter().any(|(name, _)| name == "message_stop"));
    assert_eq!(upstream.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_error_inside_pre_output_hold_still_fails_over_without_leaking_prefix() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_hold_failed", 111)),
        ExternalStreamFakeStep::delay(Duration::from_millis(100)),
        ExternalStreamFakeStep::chunk(external_sse_error("hold window upstream failure")),
    ])
    .await;
    let healthy = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_hold_ok", 111)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("from-second-pool")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta(111, 4)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    create_messages_pool(&postgres, "hold-failing", 1, &failing.base_url).await;
    create_messages_pool(&postgres, "hold-healthy", 10, &healthy.base_url).await;

    let request_id = "req_stream_hold_failover";
    let (mut route, _recorder) = external_stream_route(request_id, "err_stream_hold_failover");
    // 错误发生在保留窗口内：还没向客户端写任何字节，必须照常换池。
    route.stream_pre_output_hold = Some(Duration::from_secs(5));
    let response = match timeout(
        Duration::from_secs(8),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("failover stream should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("an error inside the hold window must fail over: {error:?}")
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("from-second-pool"));
    assert!(
        !body.contains("msg_hold_failed"),
        "the failed attempt's buffered message_start must not leak"
    );
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(healthy.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_keepalive_emits_ping_during_silent_gap_after_output() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_keepalive_a", 111)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("before-gap")),
        ExternalStreamFakeStep::delay(Duration::from_millis(1_500)),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("after-gap")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta(111, 4)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    create_messages_pool(&postgres, "stream-keepalive-ping", 1, &upstream.base_url).await;

    let request_id = "req_stream_keepalive_ping";
    let (route, recorder) = external_stream_route(request_id, "err_stream_keepalive_ping");
    let mut config = external_stream_config_for_test();
    // 预输出阶段缓冲语义事件以支持重试；输出提交后再验证 keepalive。
    config.stream_idle_timeout_secs = 3;
    let response = match timeout(
        Duration::from_secs(8),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("keepalive stream should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("keepalive stream should not fail over: {error:?}")
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("msg_keepalive_a"));
    assert!(body.contains("after-gap"));
    assert!(body.contains("event: ping"));
    let message_start_pos = body
        .find("msg_keepalive_a")
        .expect("message_start should be present");
    let ping_pos = body
        .find("event: ping")
        .expect("keepalive ping should be present");
    let text_start_pos = body
        .find("content_block_start")
        .expect("delayed content_block_start should be present");
    assert!(
        message_start_pos < ping_pos,
        "ping must come after initial stream output"
    );
    assert!(
        text_start_pos < ping_pos,
        "semantic output must be committed before the keepalive interval"
    );

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.downstream_stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(record.output_tokens, 4);
    assert_eq!(record.external_attempts.len(), 1);
    assert_eq!(record.external_attempts[0].action, "success");
    assert_eq!(upstream.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_pre_output_eof_read_error_and_idle_fail_over_to_next_pool() {
    for (case, steps) in [
        (
            "eof",
            vec![ExternalStreamFakeStep::chunk(external_sse_message_start(
                "msg_eof_a",
                111,
            ))],
        ),
        (
            "read_error",
            vec![
                ExternalStreamFakeStep::chunk(external_sse_message_start("msg_read_a", 111)),
                ExternalStreamFakeStep::error("controlled fake upstream body error"),
            ],
        ),
        (
            "idle",
            vec![
                ExternalStreamFakeStep::chunk(external_sse_message_start("msg_idle_a", 111)),
                ExternalStreamFakeStep::delay(Duration::from_millis(1_500)),
                ExternalStreamFakeStep::chunk(external_sse_error("late idle failure")),
            ],
        ),
    ] {
        let Some((manager, postgres)) = test_account_manager().await else {
            return;
        };
        let failing = ExternalStreamFakeServer::start(steps).await;
        let succeeding = ExternalStreamFakeServer::start(external_stream_success_steps(
            &format!("msg_{case}_b"),
            &format!("ok-{case}-from-b"),
            222,
            7,
        ))
        .await;
        create_messages_pool(
            &postgres,
            &format!("stream-pre-output-{case}-a"),
            1,
            &failing.base_url,
        )
        .await;
        create_messages_pool(
            &postgres,
            &format!("stream-pre-output-{case}-b"),
            10,
            &succeeding.base_url,
        )
        .await;

        let request_id = format!("req_stream_pre_output_{case}_failover");
        let (route, recorder) =
            external_stream_route(request_id.clone(), format!("err_stream_pre_output_{case}"));
        let response = match timeout(
            Duration::from_secs(6),
            manager.forward_with_failover_result(external_stream_config_for_test(), route),
        )
        .await
        .unwrap_or_else(|_| panic!("{case}: failover should finish"))
        {
            AccountForwardOutcome::Response(response) => response,
            AccountForwardOutcome::FinalError(error) => {
                panic!("{case}: pre-output stream failure should fail over: {error:?}")
            }
        };
        let (body, stream_error) = read_response_body_text_allow_error(response).await;
        assert_eq!(stream_error, None, "{case}");
        assert!(body.contains(&format!("ok-{case}-from-b")), "{case}");
        assert!(!body.contains("msg_eof_a"), "{case}");
        assert!(!body.contains("msg_read_a"), "{case}");
        assert!(!body.contains("msg_idle_a"), "{case}");
        assert!(
            !body.contains("controlled fake upstream body error"),
            "{case}"
        );
        assert_eq!(failing.snapshot(), 1, "{case}");
        assert_eq!(succeeding.snapshot(), 1, "{case}");

        let record = usage_record_for_request(&recorder, &request_id);
        assert_eq!(record.status, UsageRecordStatus::Success, "{case}");
        assert_eq!(record.external_attempts.len(), 2, "{case}");
        assert_eq!(record.external_attempts[0].action, "retry_next", "{case}");
        assert_eq!(record.external_attempts[1].action, "success", "{case}");
        assert_eq!(record.output_tokens, 7, "{case}");

        postgres.drop_test_schema().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_pre_output_hold_commits_message_start_and_pings_before_first_output() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // 上游先发 message_start，然后在首个语义输出前长时间静默（模拟长 thinking）。
    let upstream = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_hold_a", 111)),
        ExternalStreamFakeStep::delay(Duration::from_millis(2_500)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta("after-hold")),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta(111, 4)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ])
    .await;
    create_messages_pool(&postgres, "stream-pre-output-hold", 1, &upstream.base_url).await;

    let request_id = "req_stream_pre_output_hold";
    let (mut route, recorder) = external_stream_route(request_id, "err_stream_pre_output_hold");
    route.stream_pre_output_hold = Some(Duration::from_millis(500));
    let mut config = external_stream_config_for_test();
    // 空闲超时长于静默间隔，保留窗口到期后由 1 秒间隔的 ping 保活。
    config.stream_idle_timeout_secs = 3;
    // The hold-window commit only applies when the first-output timeout is disabled.
    config.stream_first_output_timeout_secs = 0;
    let response = match timeout(
        Duration::from_secs(8),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("held stream should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("held stream should not fail over: {error:?}")
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    let message_start_pos = body
        .find("msg_hold_a")
        .expect("message_start should be present");
    let ping_pos = body
        .find("event: ping")
        .expect("ping must be sent while the upstream is silent");
    let text_start_pos = body
        .find("content_block_start")
        .expect("delayed content_block_start should be present");
    assert!(
        message_start_pos < ping_pos,
        "message_start is committed before keepalive"
    );
    assert!(
        ping_pos < text_start_pos,
        "keepalive must cover the silent gap before the first semantic output"
    );
    assert!(body.contains("after-hold"));

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 1);
    assert_eq!(upstream.snapshot(), 1);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_pre_output_retry_disabled_returns_original_stream_error_without_failover() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_disabled_a", 111)),
        ExternalStreamFakeStep::chunk(external_sse_error("raw disabled retry secret")),
    ])
    .await;
    let succeeding = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_disabled_b",
        "should-not-run",
        222,
        8,
    ))
    .await;
    let mut disabled_pool_request = create_pool_request("stream-pre-output-disabled-a", 1, true);
    disabled_pool_request.base_url = failing.base_url.clone();
    disabled_pool_request.max_concurrent_requests = 4;
    disabled_pool_request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    disabled_pool_request.pre_output_stream_retry_mode = StreamRetryMode::Disabled;
    postgres
        .create_account(disabled_pool_request)
        .await
        .unwrap();
    create_messages_pool(
        &postgres,
        "stream-pre-output-disabled-b",
        10,
        &succeeding.base_url,
    )
    .await;

    let request_id = "req_stream_pre_output_retry_disabled";
    let (route, recorder) = external_stream_route(request_id, "err_stream_pre_output_disabled");
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("disabled retry stream should return response")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!(
                "disabled retry keeps current stream behavior, not final dispatch error: {error:?}"
            )
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("msg_disabled_a"));
    assert!(body.contains(envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE));
    assert!(!body.contains("raw disabled retry secret"));
    assert!(!body.contains("should-not-run"));
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 0);

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::StreamError);
    assert_eq!(record.error_type.as_deref(), Some("stream_error"));
    assert_eq!(
        record.error_message.as_deref(),
        Some("external upstream emitted an error event")
    );
    assert_eq!(record.external_attempts.len(), 1);
    assert_eq!(record.external_attempts[0].action, "success");

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_protocol_only_then_error_event_fails_over_without_leaking_prefix() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_protocol_only_a", 111)),
        ExternalStreamFakeStep::chunk(external_sse_ping()),
        ExternalStreamFakeStep::chunk(external_sse_error("raw protocol-only failure")),
    ])
    .await;
    let succeeding = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_protocol_only_b",
        "ok-after-ping",
        222,
        6,
    ))
    .await;
    create_messages_pool(
        &postgres,
        "stream-protocol-only-error-a",
        1,
        &failing.base_url,
    )
    .await;
    create_messages_pool(
        &postgres,
        "stream-protocol-only-error-b",
        10,
        &succeeding.base_url,
    )
    .await;

    let request_id = "req_stream_protocol_only_error_failover";
    let (route, recorder) = external_stream_route(request_id, "err_stream_protocol_only_error");
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("protocol-only pre-output error failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("protocol-only pre-output error should fail over: {error:?}")
        }
    };
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("ok-after-ping"));
    assert!(body.contains("msg_protocol_only_b"));
    assert!(!body.contains("msg_protocol_only_a"));
    assert!(!body.contains("raw protocol-only failure"));
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 1);

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.external_attempts.len(), 2);
    assert_eq!(record.external_attempts[0].action, "retry_next");
    assert_eq!(record.external_attempts[1].action, "success");

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_stream_pre_output_error_event_fails_over_and_keeps_success_usage_clean() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalStreamFakeServer::start(vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start("msg_a", 111)),
        ExternalStreamFakeStep::chunk(external_sse_error("raw upstream failure secret")),
    ])
    .await;
    let succeeding = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_b",
        "ok-from-b",
        222,
        5,
    ))
    .await;
    let pool_a =
        create_messages_pool(&postgres, "stream-pre-output-error-a", 1, &failing.base_url).await;
    let pool_b = create_messages_pool(
        &postgres,
        "stream-pre-output-error-b",
        10,
        &succeeding.base_url,
    )
    .await;

    let request_id = "req_stream_pre_output_error_failover";
    let (route, recorder) = external_stream_route(request_id, "err_stream_pre_output_error");
    let response = match timeout(
        Duration::from_secs(5),
        manager.forward_with_failover_result(external_stream_config_for_test(), route),
    )
    .await
    .expect("pre-output error event failover should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("pre-output error should fail over to healthy pool: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(body.contains("ok-from-b"));
    assert!(body.contains("msg_b"));
    assert!(!body.contains("msg_a"));
    assert!(!body.contains("raw upstream failure secret"));
    assert_eq!(failing.snapshot(), 1);
    assert_eq!(succeeding.snapshot(), 1);

    let record = usage_record_for_request(&recorder, request_id);
    assert_eq!(record.status, UsageRecordStatus::Success);
    assert_eq!(record.account_id, Some(pool_b.id));
    assert_eq!(record.external_attempts.len(), 2);
    assert_eq!(record.external_attempts[0].pool_id, pool_a.id);
    assert_eq!(record.external_attempts[0].action, "retry_next");
    assert_eq!(
        record.external_attempts[0].error_type.as_deref(),
        Some("protocol_error")
    );
    assert_eq!(record.external_attempts[1].pool_id, pool_b.id);
    assert_eq!(record.external_attempts[1].action, "success");
    let billing = record
        .account_billing
        .as_ref()
        .expect("successful stream billing");
    assert_eq!(billing.raw_usage.input_tokens, 222);
    assert_eq!(billing.raw_usage.output_tokens, 5);
    assert_eq!(billing.reported_usage.input_tokens, 222);
    assert_eq!(billing.reported_usage.output_tokens, 5);
    assert_ne!(billing.raw_usage.input_tokens, 111);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_commit_stream_returns_client_model_instead_of_upstream_model() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = ExternalStreamFakeServer::start(external_stream_success_steps(
        "msg_client_model_early",
        "hello",
        12,
        3,
    ))
    .await;
    create_early_commit_pool(&postgres, "client-model-early", 1, &upstream.base_url).await;
    let (mut route, recorder) =
        external_stream_route("req_client_model_early", "err_client_model_early");
    route.client_model = Some(CLIENT_REQUESTED_MODEL.to_string());

    let response = forward_early_commit(&manager, early_commit_config_for_test(), route).await;
    let (body, stream_error) = read_response_body_text_allow_error(response).await;
    assert_eq!(stream_error, None);
    assert!(!body.contains("claude-sonnet-4-6"), "{body}");
    let events = parse_downstream_sse(&body);
    let starts = downstream_events_named(&events, "message_start");
    assert_eq!(starts.len(), 1, "{body}");
    assert_eq!(starts[0]["message"]["model"], CLIENT_REQUESTED_MODEL);
    let record = wait_for_usage_record(&recorder, "req_client_model_early").await;
    assert_eq!(
        record.upstream_response_model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn refactor_sse_chain_matches_legacy_byte_for_byte() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/refactor_snapshots/sse_chain.json"
    )))
    .unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 48);
    let streams = sse_chain_comparison_streams();
    let mut case_index = 0;
    for (index, events) in streams.iter().enumerate() {
        let inputs_hex = events.iter().map(hex::encode).collect::<Vec<_>>();
        assert_eq!(json!(inputs_hex), fixture["streams_hex"][index]);
        for with_projection in [false, true] {
            for with_transcript in [false, true] {
                for client_model in [None, Some("client-model")] {
                    let case = &cases[case_index];
                    case_index += 1;
                    assert_eq!(case["stream"], json!(index));
                    assert_eq!(case["with_projection"], json!(with_projection));
                    assert_eq!(case["with_transcript"], json!(with_transcript));
                    assert_eq!(case["client_model"], json!(client_model));
                    let legacy = case["outputs_hex"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|value| hex::decode(value.as_str().unwrap()).unwrap())
                        .collect::<Vec<_>>();
                    let legacy_summary = case["summary"].as_str().unwrap();
                    let (current, current_summary) = run_sse_chain(
                        current_sse_chain,
                        events,
                        with_projection,
                        with_transcript,
                        client_model,
                    );
                    let label = format!(
                        "stream={index} projection={with_projection} transcript={with_transcript} client_model={client_model:?}"
                    );
                    assert_eq!(legacy.len(), current.len(), "{label}: event count");
                    for (event_index, (left, right)) in legacy.iter().zip(&current).enumerate() {
                        assert_eq!(
                            String::from_utf8_lossy(left),
                            String::from_utf8_lossy(right),
                            "{label}: event {event_index}"
                        );
                        assert_eq!(left, right, "{label}: exact event {event_index} bytes");
                    }
                    assert_eq!(legacy_summary, current_summary, "{label}: capture");
                }
            }
        }
    }
    assert_eq!(case_index, cases.len());
}

#[test]
fn refactor_sse_chain_frozen_output_snapshot() {
    let streams = sse_chain_comparison_streams();
    let mut cases = Vec::new();
    for (index, events) in streams.iter().enumerate() {
        for with_projection in [false, true] {
            for with_transcript in [false, true] {
                for client_model in [None, Some("client-model")] {
                    let (outputs, summary) = run_sse_chain(
                        current_sse_chain,
                        events,
                        with_projection,
                        with_transcript,
                        client_model,
                    );
                    cases.push(json!({
                        "stream": index,
                        "with_projection": with_projection,
                        "with_transcript": with_transcript,
                        "client_model": client_model,
                        "outputs_hex": outputs.iter().map(hex::encode).collect::<Vec<_>>(),
                        "summary": summary,
                    }));
                }
            }
        }
    }
    crate::refactor_snapshots::assert_snapshot(
        "sse_chain.json",
        &json!({
            "encoding": "hex",
            "streams_hex": streams
                .iter()
                .map(|events| events.iter().map(hex::encode).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            "cases": cases,
        }),
    );
}

#[test]
fn refactor_sse_chain_diagnostics_and_zero_repair_match_legacy_per_event() {
    let fixture: serde_json::Value = serde_json::from_reader(flate2::read::GzDecoder::new(
        &include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/refactor_snapshots/sse_chain_diagnostics_legacy.json.gz"
        ))[..],
    ))
    .unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 384);
    let mut case_index = 0;
    let streams = [
        vec![
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"bad \xff suffix\"},\"usage\":{\"output_tokens\":4}}\n\n".to_vec(),
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"bad \xff detail\"}}\n\n".to_vec(),
        ],
        vec![
            b"event: ignored\nevent: \nevent: ping\ndata:\ndata: [DONE]\n\n".to_vec(),
            b"event: error\nevent: ping\ndata: [DONE]\n\n".to_vec(),
        ],
        vec![
            b"event: message_delta\ndata:\t{\"type\":\"message_delta\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}} \ndata: {\"type\":\"message_delta\",\"delta\":{\"usage\":{\"input_tokens\":17,\"output_tokens\":4},\"stop_reason\":\"stop\"}}\n\n".to_vec(),
            b"data: {\"type\":\"message_delta\",\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n".to_vec(),
        ],
        vec![
            b"event: message_start\r\ndata: {\"type\":\"message_start\",\r\ndata:\t\"message\":{\"model\":\"upstream\",\"usage\":{\"input_tokens\":9,\"output_tokens\":1}}}\r\n\r\n".to_vec(),
            "event: content_block_delta\r\ndata:\u{2003}{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"中文答复\"}} \r\n\r\n".as_bytes().to_vec(),
        ],
        vec![
            external_sse_message_start("msg_zero_diag", 0).into_bytes(),
            external_sse_text_start().into_bytes(),
            external_sse_text_delta(ZERO_USAGE_REPLY_TEXT).into_bytes(),
            b"event: message_delta\ndata:\t{\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"prompt_tokens\":0,\"completion_tokens\":0}}\n\n".to_vec(),
            external_sse_message_stop().into_bytes(),
        ],
        vec![
            b"data: {\"type\":\"message_\\u0073tart\",\"message\":{\"model\":\"escaped\",\"us\\u0061ge\":{\"input_tokens\":7,\"output_tokens\":1}}}\n\n".to_vec(),
            b"data: {\"type\":\"err\\u006fr\",\"error\":{\"message\":\"detail\"}}\n\n".to_vec(),
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}".to_vec(),
        ],
    ];
    for (stream_index, events) in streams.iter().enumerate() {
        let inputs_hex = events.iter().map(hex::encode).collect::<Vec<_>>();
        assert_eq!(json!(inputs_hex), fixture["streams_hex"][stream_index]);
        for (usage_debug, wire_debug) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            for with_projection in [false, true] {
                for with_transcript in [false, true] {
                    for with_zero_repair in [false, true] {
                        for client_model in [None, Some("client-model")] {
                            let case = &cases[case_index];
                            case_index += 1;
                            assert_eq!(case["stream"], json!(stream_index));
                            assert_eq!(case["usage_debug"], json!(usage_debug));
                            assert_eq!(case["wire_debug"], json!(wire_debug));
                            assert_eq!(case["with_projection"], json!(with_projection));
                            assert_eq!(case["with_transcript"], json!(with_transcript));
                            assert_eq!(case["with_zero_repair"], json!(with_zero_repair));
                            assert_eq!(case["client_model"], json!(client_model));
                            let legacy = (
                                case["outputs_hex"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .map(|value| hex::decode(value.as_str().unwrap()).unwrap())
                                    .collect::<Vec<_>>(),
                                case["snapshots"].as_array().unwrap().clone(),
                            );
                            let current = run_sse_diagnostic_comparison_chain(
                                current_sse_chain,
                                events,
                                (usage_debug, wire_debug),
                                with_projection,
                                with_transcript,
                                with_zero_repair,
                                client_model,
                            );
                            let label = format!(
                                "stream={stream_index} usage_debug={usage_debug} wire_debug={wire_debug} projection={with_projection} transcript={with_transcript} zero={with_zero_repair} model={client_model:?}"
                            );
                            assert_eq!(legacy.0, current.0, "{label}: exact output bytes");
                            assert_eq!(
                                legacy.1, current.1,
                                "{label}: per-event diagnostic capture"
                            );
                            assert_eq!(legacy.0.len(), current.0.len(), "{label}: event count");
                            for (event_index, (left, right)) in
                                legacy.0.iter().zip(&current.0).enumerate()
                            {
                                assert_eq!(left, right, "{label}: exact event {event_index} bytes");
                            }
                            assert_eq!(legacy.1.len(), current.1.len(), "{label}: snapshot count");
                            for (event_index, (left, right)) in
                                legacy.1.iter().zip(&current.1).enumerate()
                            {
                                assert_eq!(left, right, "{label}: event {event_index} diagnostic");
                            }
                        }
                    }
                }
            }
        }
    }

    assert_eq!(case_index, cases.len());
}

#[test]
#[ignore = "manual current processing-chain CPU fixture"]
fn refactor_sse_processing_chain_cpu_fixture_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;

    let selected = "current";
    let chain: SseChain = current_sse_chain;
    let batches = std::env::var("REFACTOR_SSE_BENCH_BATCHES")
        .ok()
        .map(|value| value.parse::<usize>().expect("positive batch count"))
        .unwrap_or(128);
    assert!(batches > 0);

    let frozen = sse_chain_comparison_streams();
    let mut text = frozen[0].clone();
    let delta = text[3].clone();
    text.splice(3..4, std::iter::repeat_n(delta, 16));
    let mut thinking_and_tool = frozen[1].clone();
    thinking_and_tool.insert(
        3,
        b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n"
            .to_vec(),
    );
    let streams = [text, thinking_and_tool, frozen[4].clone()];
    let events_per_batch = streams.iter().map(Vec::len).sum::<usize>();
    let mut input_hasher = Sha256::new();
    for stream in &streams {
        for event in stream {
            input_hasher.update((event.len() as u64).to_le_bytes());
            input_hasher.update(event);
        }
    }
    let input_sha256 = hex::encode(input_hasher.finalize());
    let route = test_route("claude-sonnet-4-6");
    let pool = zero_repair_pool();
    let mask = ExternalStreamErrorMask {
        request_id: "req_cpu_fixture".to_string(),
        error_id: "req_01cpu_fixture".to_string(),
        pool_id: 1,
        pool_name: "cpu-fixture".to_string(),
    };
    let plan = ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
    let previous_seed = fastrand::get_seed();
    let total_started = Instant::now();
    let mut total_events = 0usize;
    let mut total_output_bytes = 0usize;
    let mut total_capture_output_tokens = 0i64;
    for (with_projection, with_transcript) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let started = Instant::now();
        let mut scenario_bytes = 0usize;
        let mut scenario_capture_output_tokens = 0i64;
        for _ in 0..batches {
            for stream in &streams {
                fastrand::seed(7);
                let projection = with_projection
                    .then(|| projection_context(&route, &pool, 0))
                    .flatten();
                let capture = Arc::new(SyncMutex::new(ExternalUsageCapture::default()));
                let mut transcript = with_transcript
                    .then(|| ExternalAnthropicTranscriptState::new(["Bash".to_string()]));
                for event in stream {
                    let output = chain(
                        black_box(event),
                        projection.as_ref(),
                        Some(&capture),
                        Some(&mask),
                        plan,
                        transcript.as_mut(),
                        Some("client-model"),
                    );
                    scenario_bytes = scenario_bytes.saturating_add(output.len());
                    black_box(output);
                }
                if let Some(state) = transcript.as_mut() {
                    let output = state.finish();
                    scenario_bytes = scenario_bytes.saturating_add(output.len());
                    black_box(output);
                }
                let capture = capture.lock();
                scenario_capture_output_tokens += i64::from(capture.estimated_output_tokens);
                black_box((
                    capture.raw,
                    capture.shaped,
                    capture.reported,
                    capture.upstream_usage.snapshot(),
                    &capture.upstream_response_model,
                    &capture.stream_error_message,
                ));
            }
        }
        let scenario_events = batches * events_per_batch;
        total_events += scenario_events;
        total_output_bytes += scenario_bytes;
        total_capture_output_tokens += scenario_capture_output_tokens;
        eprintln!(
            "processing_chain={selected} projection={with_projection} history={with_transcript} events={scenario_events} output_bytes={scenario_bytes} capture_output_tokens={scenario_capture_output_tokens} wall_ms={}",
            started.elapsed().as_millis(),
        );
    }
    fastrand::seed(previous_seed);
    eprintln!(
        "processing_chain={selected} input_sha256={input_sha256} batches={batches} events={total_events} output_bytes={total_output_bytes} capture_output_tokens={total_capture_output_tokens} wall_ms={} scope=processing_chain_without_final_yield_guard",
        total_started.elapsed().as_millis(),
    );
    black_box((
        total_events,
        total_output_bytes,
        total_capture_output_tokens,
    ));
}
