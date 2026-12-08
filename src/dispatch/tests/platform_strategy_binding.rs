//! 路由 → 平台 → 缓存策略绑定的网关级验证：真实 Router、PostgreSQL、Redis 与本地 mock 上游。
//!
//! mock 上游回放的是此前用真实账号（第三方 Gemini 协议中转，模型 gemini-4-hydrogen）录到的数据：
//! 请求体、响应结构与 usageMetadata 都是当时的原值，经网关透传录得，去掉了网关回写的
//! `modelVersion`；不含密钥与域名，`responseId` 和 `thoughtSignature` 换成占位值。
//! 测试全程不访问真实上游，也不调度真实账号。
use super::gemini_g4::{MockUpstream, Reply, send, sse_values};
use super::*;
use crate::config::routes::RouteConfig;
use crate::usage::UsageRecorder;
use axum::Router;
use serde_json::{Value, json};
use tower::ServiceExt;

pub(super) const DOWNSTREAM_KEY: &str = "binding-client-key";
pub(super) const UPSTREAM_KEY: &str = "binding-upstream-key";
pub(super) const MODEL: &str = "gemini-4-hydrogen";
pub(super) const CLAUDE_MODEL: &str = "claude-sonnet-4-5";

/// 录制 A（非流式）的请求体。
pub(super) const RECORDED_NONSTREAM_REQUEST: &str = r#"{"contents":[{"role":"user","parts":[{"text":"用中文回复一句话：你是谁"}]}],"generationConfig":{"maxOutputTokens":256}}"#;
/// 录制 A 的上游响应。
pub(super) const RECORDED_NONSTREAM_RESPONSE: &str = r#"{"candidates":[{"content":{"parts":[{"text":"我是 Gemini 4 Hydrogen，一个由 Google 构建的大型语言模型。"}],"role":"model"},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":58,"candidatesTokenCount":15,"totalTokenCount":281,"thoughtsTokenCount":208}}"#;
/// 真实运行时网关为录制 A 记下的本地输入估算（usage 记录的 requestInputTokens）。
const RECORDED_NONSTREAM_LOCAL_INPUT: i32 = 18;

/// 录制 B（流式）的请求体。
const RECORDED_STREAM_REQUEST: &str = r#"{"contents":[{"role":"user","parts":[{"text":"数到三"}]}],"generationConfig":{"maxOutputTokens":128}}"#;
/// 录制 B 的上游事件。第三个事件在录制里只剩网关回写的 `modelVersion`，按空对象回放。
const RECORDED_STREAM_EVENTS: [&str; 3] = [
    r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"一，二，三。"}]}}],"usageMetadata":{"promptTokenCount":37,"candidatesTokenCount":6,"totalTokenCount":90,"thoughtsTokenCount":47},"responseId":"recorded-response-id"}"#,
    r#"{"candidates":[{"content":{"role":"model","parts":[{"thoughtSignature":"recorded-thought-signature-placeholder","text":""}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":37,"candidatesTokenCount":7,"totalTokenCount":91,"thoughtsTokenCount":47},"responseId":"recorded-response-id"}"#,
    r#"{}"#,
];
/// 真实运行时网关为录制 B 记下的本地输入估算。
const RECORDED_STREAM_LOCAL_INPUT: i32 = 4;

fn gemini_prefix(strategy: PromptCacheStrategyType) -> String {
    format!("/gemini/gem-{}", strategy.as_str().replace('_', "-"))
}

fn claude_prefix(strategy: PromptCacheStrategyType) -> String {
    format!("/dfcache/cla-{}", strategy.as_str().replace('_', "-"))
}

/// 一条路由只属于一个平台（由前缀决定）、挂一个策略。
fn bound_route(prefix: &str, platform: Platform, strategy: PromptCacheStrategyType) -> RouteConfig {
    let mut route = RouteConfig::new(prefix);
    assert_eq!(route.platform, platform, "{prefix}");
    route.cache_policy.cache_type = Some(strategy);
    route
}

fn bound_routes() -> Vec<RouteConfig> {
    PromptCacheStrategyType::ALL
        .into_iter()
        .flat_map(|strategy| {
            [
                bound_route(&gemini_prefix(strategy), Platform::Gemini, strategy),
                bound_route(&claude_prefix(strategy), Platform::Claude, strategy),
            ]
        })
        .collect()
}

fn binding_router(manager: DispatchManager, recorder: Arc<UsageRecorder>) -> Router {
    let mut config = gateway_test_config();
    config.routes.routes.extend(bound_routes());
    router_with_config(
        manager,
        recorder,
        config,
        Arc::new(crate::models::catalog::ModelCapabilitiesCatalog::new()),
    )
}

/// 网关级测试共用的运行配置：账号调度打开，等待与重试限制在几秒内。
pub(super) fn gateway_test_config() -> Config {
    let mut config = Config::default();
    config.accounts.enabled = true;
    config.accounts.dispatch_max_wait_secs = 3;
    config.accounts.retry_max_attempts = 3;
    config.accounts.same_pool_retry_count = 0;
    config.accounts.stream_pre_output_retry_enabled = true;
    config.accounts.stream_first_output_timeout_secs = 2;
    config.accounts.stream_idle_timeout_secs = 2;
    config.route_features.defaults.return_request_model = true;
    config
}

/// 用给定配置起真实 Router（内部路径）；路由先补 id 并过一遍保存时的校验。
pub(super) fn router_with_config(
    manager: DispatchManager,
    recorder: Arc<UsageRecorder>,
    config: Config,
    model_capabilities: Arc<crate::models::catalog::ModelCapabilitiesCatalog>,
) -> Router {
    crate::gateway::router::create_router(router_dependencies(
        manager,
        recorder,
        config,
        model_capabilities,
    ))
}

/// 与线上相同的入口：对外地址（平台前缀必填）先换算成内部路径再进 Router。
/// `legacy_unprefixed` 是升级过渡开关。
pub(super) fn public_router_with_config(
    manager: DispatchManager,
    recorder: Arc<UsageRecorder>,
    config: Config,
    model_capabilities: Arc<crate::models::catalog::ModelCapabilitiesCatalog>,
    legacy_unprefixed: bool,
) -> Router {
    crate::gateway::router::create_public_router(
        router_dependencies(manager, recorder, config, model_capabilities),
        legacy_unprefixed,
    )
}

fn router_dependencies(
    manager: DispatchManager,
    recorder: Arc<UsageRecorder>,
    mut config: Config,
    model_capabilities: Arc<crate::models::catalog::ModelCapabilitiesCatalog>,
) -> crate::gateway::router::AnthropicRouterDependencies {
    config.routes = config.routes.clone().assign_route_ids();
    // 与管理端保存、启动加载同一条校验：路由 → 平台 → 策略的绑定必须合法。
    config
        .routes
        .validate_with_config(&config)
        .expect("platform bound routes must validate");
    crate::gateway::router::AnthropicRouterDependencies {
        runtime: crate::config::runtime::RuntimeConfigStore::new(config, None),
        request_api_keys: Arc::new(crate::common::auth::RequestApiKeyStore::new([
            DOWNSTREAM_KEY,
        ])),
        request_admission: Arc::new(crate::gateway::admission::RequestAdmissionController::new(
            crate::config::RequestAdmissionConfig::disabled(),
        )),
        usage_recorder: recorder,
        prompt_cache: Arc::new(crate::shaping::tracker::PromptCacheTracker::default()),
        prompt_cache_creation_controller: Arc::new(
            crate::shaping::creation_control::PromptCacheCreationController::default(),
        ),
        pricing_catalog: Arc::new(crate::billing::catalog::PricingCatalog::new()),
        model_capabilities,
        account_manager: Some(Arc::new(manager)),
    }
}

async fn create_bound_pool(
    postgres: &PostgresStore,
    name: &str,
    server: &MockUpstream,
    platform: Platform,
) -> Account {
    let models: &[&str] = match platform {
        Platform::Gemini => &[MODEL],
        Platform::Claude => &[],
    };
    create_platform_pool(postgres, name, server, platform, models).await
}

/// 建一个指向 mock 上游的账号；`models` 非空时账号只接受这些模型。
pub(super) async fn create_platform_pool(
    postgres: &PostgresStore,
    name: &str,
    server: &MockUpstream,
    platform: Platform,
    models: &[&str],
) -> Account {
    let mut request = create_pool_request(name, 1, true);
    request.platform = platform;
    request.base_url = server.base_url.clone();
    request.api_key = UPSTREAM_KEY.into();
    request.auth_type = match platform {
        Platform::Gemini => AccountAuthType::XGoogApiKey,
        Platform::Claude => AccountAuthType::Bearer,
    };
    request.max_concurrent_requests = 4;
    if !models.is_empty() {
        request.model_filter_mode = crate::common::contracts::models::ModelFilterMode::Allowlist;
        request.supported_models = models.iter().map(|model| model.to_string()).collect();
    }
    // 路由挂的策略只对按路由策略投影的账号生效。
    request.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    request.pre_output_stream_retry_mode = StreamRetryMode::Enabled;
    postgres.create_account(request).await.unwrap()
}

fn gemini_path(strategy: PromptCacheStrategyType, action: &str, query: &str) -> String {
    format!(
        "{}/v1beta/models/{MODEL}:{action}?key={DOWNSTREAM_KEY}{query}",
        gemini_prefix(strategy)
    )
}

pub(super) async fn send_claude(
    app: Router,
    path: &str,
    body: &Value,
) -> (StatusCode, HeaderMap, Bytes) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-api-key", DOWNSTREAM_KEY)
        .header("anthropic-version", "2023-06-01")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = timeout(Duration::from_secs(6), app.oneshot(request))
        .await
        .expect("router headers deadline")
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = timeout(
        Duration::from_secs(6),
        axum::body::to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .expect("router body deadline")
    .unwrap();
    (status, headers, body)
}

/// Gemini 线上格式没有缓存写入字段，数值自洽：total = prompt + toolUse + candidates + thoughts，读取不超过 prompt。
fn assert_gemini_wire_usage(wire: &Value, label: &str) {
    let count = |field: &str| wire.get(field).and_then(Value::as_i64).unwrap_or(0);
    for field in [
        "cache_creation_input_tokens",
        "cache_creation",
        "cacheCreationInputTokens",
        "cacheCreationTokenCount",
        "cacheControl",
        "ttl",
    ] {
        assert!(wire.get(field).is_none(), "{label}: 不应出现 {field}");
    }
    assert_eq!(
        count("totalTokenCount"),
        count("promptTokenCount")
            + count("toolUsePromptTokenCount")
            + count("candidatesTokenCount")
            + count("thoughtsTokenCount"),
        "{label}: {wire}"
    );
    assert!(
        count("cachedContentTokenCount") <= count("promptTokenCount"),
        "{label}: {wire}"
    );
}

fn assert_no_cache_write_recorded(usage: &UsageRecord, label: &str) {
    assert_eq!(usage.platform, Platform::Gemini, "{label}");
    assert_eq!(usage.cache_creation_input_tokens, 0, "{label}");
    assert_eq!(usage.cache_creation_5m_input_tokens, 0, "{label}");
    assert_eq!(usage.cache_creation_1h_input_tokens, 0, "{label}");
}

#[tokio::test]
async fn recorded_nonstream_exchange_replays_on_every_gemini_bound_strategy() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let recorded: Value = serde_json::from_str(RECORDED_NONSTREAM_RESPONSE).unwrap();
    let upstream = MockUpstream::start(Reply::json(recorded.clone())).await;
    create_bound_pool(
        &postgres,
        "bound-gemini-replay",
        &upstream,
        Platform::Gemini,
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let app = binding_router(manager.clone(), recorder.clone());
    for (index, strategy) in PromptCacheStrategyType::ALL.into_iter().enumerate() {
        let label = format!("{strategy:?}");
        let (status, headers, body) = send(
            app.clone(),
            &gemini_path(strategy, "generateContent", ""),
            "application/json",
            RECORDED_NONSTREAM_REQUEST.as_bytes(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{label}: {}",
            String::from_utf8_lossy(&body)
        );
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["candidates"], recorded["candidates"], "{label}");
        assert_eq!(value["modelVersion"], MODEL, "{label}");
        let wire = &value["usageMetadata"];
        assert_gemini_wire_usage(wire, &label);

        let sent = upstream.requests();
        assert_eq!(sent.len(), index + 1, "{label}");
        assert_eq!(
            sent[index].uri.path(),
            format!("/v1beta/models/{MODEL}:generateContent")
        );
        assert_eq!(
            sent[index].body.as_ref(),
            RECORDED_NONSTREAM_REQUEST.as_bytes(),
            "{label}: 上游收到的请求体逐字节等于客户端请求体"
        );
        assert_eq!(sent[index].headers["x-goog-api-key"], UPSTREAM_KEY);
        assert!(!sent[index].uri.to_string().contains(DOWNSTREAM_KEY));

        let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert_no_cache_write_recorded(&usage, &label);
        assert_eq!(
            usage.endpoint,
            format!(
                "{}/v1beta/models/{{model}}:generateContent",
                gemini_prefix(strategy)
            )
        );
        assert_eq!(
            usage.raw_upstream_usage.as_ref(),
            Some(&recorded["usageMetadata"]),
            "{label}: 原始上游 usage 原样留底"
        );
        assert_eq!(usage.cache_read_input_tokens, 0, "{label}");
        if strategy == PromptCacheStrategyType::NoCache {
            // 无缓存：输入按本地估算上报，与真实运行时网关记录的值相同；不产生读取。
            assert_eq!(
                wire["promptTokenCount"], RECORDED_NONSTREAM_LOCAL_INPUT,
                "{label}: {wire}"
            );
            assert!(wire.get("cachedContentTokenCount").is_none(), "{label}");
            assert_eq!(usage.compat_input_tokens, RECORDED_NONSTREAM_LOCAL_INPUT);
        } else {
            // 请求远小于最小可缓存长度，缓存策略不介入：下游 usage 与真实运行时客户端拿到的一致。
            assert_eq!(
                wire,
                &json!({"promptTokenCount":58,"candidatesTokenCount":15,"totalTokenCount":281,"thoughtsTokenCount":208}),
                "{label}"
            );
            assert_eq!(usage.compat_input_tokens, 58, "{label}");
            assert_eq!(usage.output_tokens, 223, "{label}");
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn recorded_stream_exchange_replays_on_every_gemini_bound_strategy() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let events = RECORDED_STREAM_EVENTS
        .iter()
        .map(|event| serde_json::from_str::<Value>(event).unwrap())
        .collect::<Vec<_>>();
    let upstream = MockUpstream::start(Reply::sse(vec![
        (Duration::ZERO, events[0].clone()),
        (Duration::from_millis(20), events[1].clone()),
        (Duration::from_millis(5), events[2].clone()),
    ]))
    .await;
    create_bound_pool(
        &postgres,
        "bound-gemini-stream",
        &upstream,
        Platform::Gemini,
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let app = binding_router(manager.clone(), recorder.clone());
    for (index, strategy) in PromptCacheStrategyType::ALL.into_iter().enumerate() {
        let label = format!("{strategy:?}");
        let (status, headers, body) = send(
            app.clone(),
            &gemini_path(strategy, "streamGenerateContent", "&alt=sse"),
            "application/json",
            RECORDED_STREAM_REQUEST.as_bytes(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{label}: {}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        let values = sse_values(&body);
        assert_eq!(values.len(), 3, "{label}: {values:?}");
        assert_eq!(values[0]["candidates"], events[0]["candidates"], "{label}");
        assert_eq!(
            values[1]["candidates"], events[1]["candidates"],
            "{label}: 终态事件连同 thoughtSignature 原样下发"
        );
        assert_eq!(
            values[2],
            json!({"modelVersion": MODEL}),
            "{label}: 尾事件与真实运行时下游收到的一致"
        );
        for value in &values[..2] {
            assert_eq!(value["modelVersion"], MODEL, "{label}");
            assert_eq!(value["responseId"], "recorded-response-id", "{label}");
            assert_gemini_wire_usage(&value["usageMetadata"], &label);
        }
        let sent = upstream.requests();
        assert_eq!(sent.len(), index + 1, "{label}");
        assert_eq!(
            sent[index].uri.path(),
            format!("/v1beta/models/{MODEL}:streamGenerateContent")
        );
        assert!(sent[index].uri.query().unwrap().contains("alt=sse"));
        assert_eq!(
            sent[index].body.as_ref(),
            RECORDED_STREAM_REQUEST.as_bytes(),
            "{label}"
        );

        let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert!(usage.stream, "{label}");
        assert_no_cache_write_recorded(&usage, &label);
        assert_eq!(
            usage.raw_upstream_usage.as_ref(),
            Some(&events[1]["usageMetadata"]),
            "{label}: 留底的是上游最后一个 usage 对象"
        );
        assert_eq!(usage.cache_read_input_tokens, 0, "{label}");
        let terminal = &values[1]["usageMetadata"];
        if strategy == PromptCacheStrategyType::NoCache {
            assert_eq!(
                terminal["promptTokenCount"], RECORDED_STREAM_LOCAL_INPUT,
                "{label}: {terminal}"
            );
            assert!(terminal.get("cachedContentTokenCount").is_none());
            assert_eq!(usage.compat_input_tokens, RECORDED_STREAM_LOCAL_INPUT);
        } else {
            assert_eq!(
                values[0]["usageMetadata"], events[0]["usageMetadata"],
                "{label}: 预览 usage 与真实运行时下游收到的一致"
            );
            assert_eq!(terminal, &events[1]["usageMetadata"], "{label}");
            assert_eq!(usage.compat_input_tokens, 37, "{label}");
            assert_eq!(usage.output_tokens, 54, "{label}");
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

/// 可缓存的长会话：系统提示远超 Gemini 的最小可缓存长度（4096），同一请求连发两次（冷、热）。
fn cacheable_gemini_request() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "systemInstruction": {"parts": [{"text": "stable binding prompt ".repeat(2000)}]},
        "contents": [
            {"role": "user", "parts": [{"text": "first stable user turn"}]},
            {"role": "model", "parts": [{"text": "history answer"}]},
            {"role": "user", "parts": [{"text": "current user turn"}]}
        ],
        "generationConfig": {"maxOutputTokens": 256}
    }))
    .unwrap()
}

/// 响应结构取自录制 A，`promptTokenCount` 换成与长提示相称的值（上游本身没有报缓存命中）。
fn cacheable_gemini_response() -> Value {
    let mut value: Value = serde_json::from_str(RECORDED_NONSTREAM_RESPONSE).unwrap();
    value["usageMetadata"]["promptTokenCount"] = json!(8_000);
    value["usageMetadata"]["totalTokenCount"] = json!(8_223);
    value
}

#[tokio::test]
async fn bound_gemini_strategies_take_effect_on_a_cacheable_conversation_without_cache_write() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = MockUpstream::start(Reply::json(cacheable_gemini_response())).await;
    create_bound_pool(&postgres, "bound-gemini-warm", &upstream, Platform::Gemini).await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let app = binding_router(manager.clone(), recorder.clone());
    let request = cacheable_gemini_request();
    for strategy in PromptCacheStrategyType::ALL {
        let mut rounds = Vec::new();
        for round in ["cold", "warm"] {
            let label = format!("{strategy:?}/{round}");
            let (status, headers, body) = send(
                app.clone(),
                &gemini_path(strategy, "generateContent", ""),
                "application/json",
                &request,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{label}: {}",
                String::from_utf8_lossy(&body)
            );
            let value: Value = serde_json::from_slice(&body).unwrap();
            let wire = value["usageMetadata"].clone();
            assert_gemini_wire_usage(&wire, &label);
            let usage =
                wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
            assert_no_cache_write_recorded(&usage, &label);
            // 线上格式与记录一致：读取进 cachedContentTokenCount，prompt = 输入 + 读取。
            let wire_read = wire
                .get("cachedContentTokenCount")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            assert_eq!(
                wire_read,
                i64::from(usage.cache_read_input_tokens),
                "{label}"
            );
            assert_eq!(
                wire["promptTokenCount"].as_i64().unwrap(),
                i64::from(usage.compat_input_tokens) + wire_read,
                "{label}: {wire}"
            );
            rounds.push(usage);
        }
        let (cold, warm) = (&rounds[0], &rounds[1]);
        assert_eq!(
            cold.cache_read_input_tokens, 0,
            "{strategy:?}: 冷请求没有可读的缓存"
        );
        if strategy == PromptCacheStrategyType::NoCache {
            assert_eq!(warm.cache_read_input_tokens, 0, "无缓存策略不产生读取");
        } else {
            assert!(
                warm.cache_read_input_tokens > 0,
                "{strategy:?}: 热请求必须命中缓存读取，实际 {warm:?}"
            );
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_entries_follow_the_route_binding() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let recorded: Value = serde_json::from_str(RECORDED_NONSTREAM_RESPONSE).unwrap();
    let upstream = MockUpstream::start(Reply::json(recorded)).await;
    create_bound_pool(&postgres, "bound-gemini-gate", &upstream, Platform::Gemini).await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(16));
    let app = binding_router(manager.clone(), recorder);
    let strategy = PromptCacheStrategyType::PrefixTool;
    let claude_body = json!({
        "model": CLAUDE_MODEL, "max_tokens": 32,
        "messages": [{"role": "user", "content": "hello"}]
    });

    // 只绑 Gemini 的路由：Gemini 入口可用，Claude 入口不存在。
    let (status, _, _) = send(
        app.clone(),
        &gemini_path(strategy, "generateContent", ""),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send_claude(
        app.clone(),
        &format!("{}/v1/messages", gemini_prefix(strategy)),
        &claude_body,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 只绑 Claude 的路由：Gemini 入口不存在。
    let (status, _, _) = send(
        app.clone(),
        &format!(
            "{}/v1beta/models/{MODEL}:generateContent?key={DOWNSTREAM_KEY}",
            claude_prefix(strategy)
        ),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        upstream.requests().len(),
        1,
        "被绑定关系挡掉的请求不会到达上游"
    );
    postgres.drop_test_schema().await.unwrap();
}

/// 同一种策略绑在不同平台上：Claude 路由会上报缓存写入，Gemini 路由永远没有写入。
#[tokio::test]
async fn same_strategy_reports_cache_write_on_claude_and_none_on_gemini() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let strategy = PromptCacheStrategyType::PrefixTool;
    let claude_upstream = MockUpstream::start(Reply::json(json!({
        "id": "msg_binding", "type": "message", "role": "assistant", "model": CLAUDE_MODEL,
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 8000, "output_tokens": 5,
            "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}
    })))
    .await;
    let gemini_upstream = MockUpstream::start(Reply::json(cacheable_gemini_response())).await;
    create_bound_pool(
        &postgres,
        "bound-claude-write",
        &claude_upstream,
        Platform::Claude,
    )
    .await;
    create_bound_pool(
        &postgres,
        "bound-gemini-write",
        &gemini_upstream,
        Platform::Gemini,
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(32));
    let app = binding_router(manager.clone(), recorder.clone());

    let claude_body = json!({
        "model": CLAUDE_MODEL, "max_tokens": 64,
        "system": [{"type": "text", "text": "stable binding prompt ".repeat(2000),
            "cache_control": {"type": "ephemeral"}}],
        "messages": [
            {"role": "user", "content": "first stable user turn"},
            {"role": "assistant", "content": "history answer"},
            {"role": "user", "content": "current user turn"}
        ]
    });
    let mut claude_rounds = Vec::new();
    for round in ["cold", "warm"] {
        let (status, headers, body) = send_claude(
            app.clone(),
            &format!("{}/v1/messages", claude_prefix(strategy)),
            &claude_body,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "claude/{round}: {}",
            String::from_utf8_lossy(&body)
        );
        let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(usage.platform, Platform::Claude);
        claude_rounds.push(usage);
    }
    assert!(
        claude_rounds[0].cache_creation_input_tokens > 0,
        "Claude 冷请求上报缓存写入：{:?}",
        claude_rounds[0]
    );
    assert!(
        claude_rounds[1].cache_read_input_tokens > 0,
        "Claude 热请求命中读取：{:?}",
        claude_rounds[1]
    );

    let request = cacheable_gemini_request();
    let mut gemini_rounds = Vec::new();
    for round in ["cold", "warm"] {
        let (status, headers, body) = send(
            app.clone(),
            &gemini_path(strategy, "generateContent", ""),
            "application/json",
            &request,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "gemini/{round}: {}",
            String::from_utf8_lossy(&body)
        );
        let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert_no_cache_write_recorded(&usage, round);
        gemini_rounds.push(usage);
    }
    assert_eq!(gemini_rounds[0].cache_read_input_tokens, 0);
    assert!(gemini_rounds[1].cache_read_input_tokens > 0);
    // 两个平台各走各的账号与上游，互不串号。
    assert_eq!(claude_upstream.requests().len(), 2);
    assert_eq!(gemini_upstream.requests().len(), 2);
    postgres.drop_test_schema().await.unwrap();
}
