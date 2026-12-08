use super::*;

use crate::config::Config;

use crate::config::StableSegmentCachePolicy;

use crate::config::{ReportedUsageFieldPolicy, ReportedUsagePathPolicy};

use crate::platform::claude::types::{Message, Metadata, OutputConfig, SystemMessage, Thinking};

use crate::usage::UsageRecordQuery;

fn test_postgres_config() -> Option<Config> {
    let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let mut config = Config::default();
    config.postgres.url = Some(url);
    config.postgres.max_connections = 2;
    Some(config)
}

fn test_redis_config() -> Option<Config> {
    let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL")?;
    let mut config = Config::default();
    config.redis.url = Some(url);
    config.redis.key_prefix = format!("claude_pool:test:account:{}", uuid::Uuid::new_v4());
    Some(config)
}

async fn test_account_manager() -> Option<(DispatchManager, Arc<PostgresStore>)> {
    let Some(postgres_config) = test_postgres_config() else {
        eprintln!("跳过外部备用池集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return None;
    };
    let Some(redis_config) = test_redis_config() else {
        eprintln!("跳过外部备用池集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
        return None;
    };
    let postgres = Arc::new(PostgresStore::connect_test(&postgres_config).await.unwrap());
    let redis = Arc::new(RedisStore::connect(&redis_config).await.unwrap());
    Some((DispatchManager::new(postgres.clone(), redis), postgres))
}

enum TestRawHttpBody {
    DeclaredOnly(usize),
    Chunked(Vec<u8>),
    DelayedFixed(Duration, Vec<u8>),
    StallBeforeHeaders(Duration),
    StallAfterPrefix,
    Fixed(Vec<u8>),
    GzipJson(Vec<u8>),
}

/// 读取一个 HTTP/1.1 请求的头部和按 Content-Length 声明的 body；读取失败或超时就停止。
async fn read_full_test_http_request(socket: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt;

    let mut request = Vec::with_capacity(8 * 1024);
    let mut chunk = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let read = match tokio::time::timeout_at(deadline, socket.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
            Ok(Ok(read)) => read,
        };
        request.extend_from_slice(&chunk[..read]);
        let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let content_length = String::from_utf8_lossy(&request[..header_end])
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        if request.len() >= header_end + 4 + content_length {
            return;
        }
    }
}

async fn spawn_test_raw_http_response(
    status: StatusCode,
    body: TestRawHttpBody,
) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        // 必须读完整个请求（含 body）再回写响应：请求体超过一次 read 的长度时，带着未读数据
        // 关闭 socket 会让内核发送 RST，客户端读响应体时就会报 decode error，掩盖真实行为。
        read_full_test_http_request(&mut socket).await;
        let reason = status.canonical_reason().unwrap_or("Test");
        match body {
            TestRawHttpBody::DeclaredOnly(length) => {
                let headers = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status.as_u16(),
                    reason,
                    length
                );
                let _ = socket.write_all(headers.as_bytes()).await;
            }
            TestRawHttpBody::Chunked(bytes) => {
                let headers = format!(
                    "HTTP/1.1 {} {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                    status.as_u16(),
                    reason
                );
                if socket.write_all(headers.as_bytes()).await.is_ok()
                    && socket
                        .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
                        .await
                        .is_ok()
                    && socket.write_all(&bytes).await.is_ok()
                {
                    let _ = socket.write_all(b"\r\n0\r\n\r\n").await;
                }
            }
            TestRawHttpBody::DelayedFixed(delay, bytes) => {
                tokio::time::sleep(delay).await;
                let headers = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status.as_u16(),
                    reason,
                    bytes.len()
                );
                if socket.write_all(headers.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(&bytes).await;
                }
            }
            TestRawHttpBody::StallBeforeHeaders(delay) => {
                tokio::time::sleep(delay).await;
            }
            TestRawHttpBody::StallAfterPrefix => {
                let headers = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nx",
                    status.as_u16(),
                    reason
                );
                let _ = socket.write_all(headers.as_bytes()).await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            TestRawHttpBody::Fixed(bytes) => {
                let headers = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status.as_u16(),
                    reason,
                    bytes.len()
                );
                if socket.write_all(headers.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(&bytes).await;
                }
            }
            TestRawHttpBody::GzipJson(bytes) => {
                let headers = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status.as_u16(),
                    reason,
                    bytes.len()
                );
                if socket.write_all(headers.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(&bytes).await;
                }
            }
        }
    });
    (format!("http://{address}"), task)
}

#[derive(Clone)]
struct ExternalMessagesFakeState {
    hits: Arc<AtomicU64>,
    status: StatusCode,
    headers: HeaderMap,
    body: serde_json::Value,
    request_bodies: Arc<SyncMutex<Vec<Bytes>>>,
}

struct ExternalMessagesFakeServer {
    base_url: String,
    hits: Arc<AtomicU64>,
    request_bodies: Arc<SyncMutex<Vec<Bytes>>>,
    task: tokio::task::JoinHandle<()>,
}

impl ExternalMessagesFakeServer {
    async fn start(status: StatusCode, body: serde_json::Value) -> Self {
        Self::start_with_headers(status, HeaderMap::new(), body).await
    }

    async fn start_with_headers(
        status: StatusCode,
        headers: HeaderMap,
        body: serde_json::Value,
    ) -> Self {
        async fn messages(
            axum::extract::State(state): axum::extract::State<ExternalMessagesFakeState>,
            body: Bytes,
        ) -> impl axum::response::IntoResponse {
            state.hits.fetch_add(1, Ordering::Relaxed);
            state.request_bodies.lock().push(body);
            (state.status, state.headers.clone(), axum::Json(state.body))
        }

        let hits = Arc::new(AtomicU64::new(0));
        let request_bodies = Arc::new(SyncMutex::new(Vec::new()));
        let state = ExternalMessagesFakeState {
            hits: hits.clone(),
            status,
            headers,
            body,
            request_bodies: request_bodies.clone(),
        };
        let app = axum::Router::new()
            .route("/v1/messages", axum::routing::post(messages))
            .route("/claude/cc/v1/messages", axum::routing::post(messages))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind external messages fake server");
        let address = listener.local_addr().expect("external messages address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve external messages fake server");
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            request_bodies,
            task,
        }
    }

    fn snapshot(&self) -> u64 {
        self.hits.load(Ordering::Acquire)
    }

    fn request_bodies(&self) -> Vec<Bytes> {
        self.request_bodies.lock().clone()
    }
}

impl Drop for ExternalMessagesFakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
enum ExternalStreamFakeStep {
    Chunk(Vec<u8>),
    Delay(Duration),
    Error(String),
}

impl ExternalStreamFakeStep {
    fn chunk(data: impl Into<Vec<u8>>) -> Self {
        Self::Chunk(data.into())
    }

    fn delay(duration: Duration) -> Self {
        Self::Delay(duration)
    }

    fn error(message: impl Into<String>) -> Self {
        Self::Error(message.into())
    }
}

#[derive(Clone)]
struct ExternalStreamFakeState {
    hits: Arc<AtomicU64>,
    concurrency: Arc<ExternalStreamFakeConcurrency>,
    status: StatusCode,
    steps: Arc<Vec<ExternalStreamFakeStep>>,
}

#[derive(Default)]
struct ExternalStreamFakeConcurrency {
    in_flight: AtomicU64,
    max_in_flight: AtomicU64,
}

struct ExternalStreamFakeInFlight(Arc<ExternalStreamFakeConcurrency>);

impl Drop for ExternalStreamFakeInFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ExternalStreamFakeServer {
    base_url: String,
    hits: Arc<AtomicU64>,
    concurrency: Arc<ExternalStreamFakeConcurrency>,
    task: tokio::task::JoinHandle<()>,
}

impl ExternalStreamFakeServer {
    async fn start(steps: Vec<ExternalStreamFakeStep>) -> Self {
        Self::start_with_status(StatusCode::OK, steps).await
    }

    async fn start_with_status(status: StatusCode, steps: Vec<ExternalStreamFakeStep>) -> Self {
        async fn messages(
            axum::extract::State(state): axum::extract::State<ExternalStreamFakeState>,
        ) -> Response {
            state.hits.fetch_add(1, Ordering::Relaxed);
            let in_flight = state.concurrency.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
            state
                .concurrency
                .max_in_flight
                .fetch_max(in_flight, Ordering::AcqRel);
            let observation = ExternalStreamFakeInFlight(state.concurrency.clone());
            let steps = state.steps.clone();
            let stream = futures::stream::unfold(
                (steps, 0usize, observation),
                |(steps, mut index, observation)| async move {
                    loop {
                        let step = steps.get(index).cloned()?;
                        index = index.saturating_add(1);
                        match step {
                            ExternalStreamFakeStep::Chunk(bytes) => {
                                return Some((
                                    Ok::<Bytes, std::io::Error>(Bytes::from(bytes)),
                                    (steps, index, observation),
                                ));
                            }
                            ExternalStreamFakeStep::Delay(duration) => {
                                tokio::time::sleep(duration).await;
                            }
                            ExternalStreamFakeStep::Error(message) => {
                                return Some((
                                    Err(std::io::Error::other(message)),
                                    (steps, index, observation),
                                ));
                            }
                        }
                    }
                },
            );
            Response::builder()
                .status(state.status)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .expect("build external stream fake response")
        }

        let hits = Arc::new(AtomicU64::new(0));
        let concurrency = Arc::new(ExternalStreamFakeConcurrency::default());
        let state = ExternalStreamFakeState {
            hits: hits.clone(),
            concurrency: concurrency.clone(),
            status,
            steps: Arc::new(steps),
        };
        let app = axum::Router::new()
            .route("/v1/messages", axum::routing::post(messages))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind external stream fake server");
        let address = listener.local_addr().expect("external stream address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve external stream fake server");
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            concurrency,
            task,
        }
    }

    fn snapshot(&self) -> u64 {
        self.hits.load(Ordering::Acquire)
    }
}

impl Drop for ExternalStreamFakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn fake_external_success_body(text: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "msg_external_retry",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 1}
    })
}

fn fake_external_error_body(message: &str) -> serde_json::Value {
    serde_json::json!({
        "error": {"type": "api_error", "message": message},
        "type": "error"
    })
}

fn external_sse_event(name: &str, value: serde_json::Value) -> String {
    format!("event: {name}\ndata: {value}\n\n")
}

fn external_sse_message_start(id: &str, input_tokens: i32) -> String {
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
                "usage": {"input_tokens": input_tokens, "output_tokens": 0}
            }
        }),
    )
}

fn external_sse_ping() -> String {
    external_sse_event("ping", serde_json::json!({"type": "ping"}))
}

fn external_sse_text_start() -> String {
    external_sse_event(
        "content_block_start",
        serde_json::json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": ""}
        }),
    )
}

fn external_sse_text_delta(text: &str) -> String {
    external_sse_event(
        "content_block_delta",
        serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": text}
        }),
    )
}

fn external_sse_text_stop() -> String {
    external_sse_event(
        "content_block_stop",
        serde_json::json!({"type": "content_block_stop", "index": 0}),
    )
}

fn external_sse_message_delta(input_tokens: i32, output_tokens: i32) -> String {
    external_sse_event(
        "message_delta",
        serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"input_tokens": input_tokens, "output_tokens": output_tokens}
        }),
    )
}

fn external_sse_message_stop() -> String {
    external_sse_event("message_stop", serde_json::json!({"type": "message_stop"}))
}

async fn read_response_body_text_allow_error(response: Response) -> (String, Option<String>) {
    let mut stream = response.into_body().into_data_stream();
    let mut body = Vec::new();
    let mut error = None;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(chunk) => body.extend_from_slice(&chunk),
            Err(err) => {
                error = Some(err.to_string());
                break;
            }
        }
    }
    (String::from_utf8_lossy(&body).into_owned(), error)
}

async fn create_messages_pool(
    postgres: &PostgresStore,
    name: &str,
    priority: i32,
    base_url: &str,
) -> Account {
    let mut request = create_pool_request(name, priority, true);
    request.base_url = base_url.to_string();
    request.max_concurrent_requests = 4;
    request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    postgres.create_account(request).await.unwrap()
}

fn external_perf_percentile_micros(sorted: &[u128], percentile: usize) -> u128 {
    let index = sorted
        .len()
        .saturating_sub(1)
        .saturating_mul(percentile.min(100))
        .saturating_add(99)
        / 100;
    sorted[index.min(sorted.len().saturating_sub(1))]
}

fn create_pool_request(name: &str, priority: i32, enabled: bool) -> CreateAccountRequest {
    CreateAccountRequest {
        platform: crate::common::contracts::platform::Platform::Claude,
        tags: Vec::new(),
        proxy_url: None,
        cost_multiplier: 1.0,
        overrides: Default::default(),
        name: name.to_string(),
        base_url: format!("https://{}.example.test", name),
        api_key: format!("sk-{}", name),
        auth_type: AccountAuthType::Bearer,
        header_profile: AccountHeaderProfile::Generic,
        append_beta_query: false,
        header_overrides: HashMap::new(),
        wire_profile: AccountWireProfile::Default,
        tls_profile: AccountTlsProfile::Default,
        enabled,
        priority,
        max_concurrent_requests: 1,
        raw_usage_source: Default::default(),
        usage_projection_mode: UsageProjectionMode::PassThrough,
        stream_response_mode: None,

        auto_disable_policy: AutoDisablePolicy::Inherit,
        pre_output_stream_retry_mode: StreamRetryMode::Inherit,
        model_mapping_mode: ModelMappingMode::PassthroughMapping,
        model_mapping_require_match: false,
        model_mapping_rules: Vec::new(),
        model_filter_mode: Default::default(),
        supported_models: Vec::new(),
        route_mode: RouteRuleMode::AllowAll,
        route_rules: Vec::new(),
        notes: None,
    }
}

fn assert_public_message_hides_internal_routing(message: &str) {
    let lower = message.to_ascii_lowercase();
    for forbidden in [
        "credential",
        "account",
        "account",
        "fallback",
        "preflight",
        "备用池",
        "账号",
        "凭据",
    ] {
        assert!(
            !lower.contains(forbidden),
            "public message leaked internal term {forbidden:?}: {message}"
        );
    }
}

pub(crate) fn test_pool(base_url: &str, _legacy_path: bool) -> Account {
    let now = Utc::now();
    Account {
        platform: crate::common::contracts::platform::Platform::Claude,
        tags: Vec::new(),
        proxy_url: None,
        cost_multiplier: 1.0,
        overrides: Default::default(),
        id: 1,
        revision: 1,
        name: "test".to_string(),
        base_url: base_url.to_string(),
        api_key: Some("sk-test".to_string()),
        masked_api_key: None,
        auth_type: AccountAuthType::Bearer,
        header_profile: AccountHeaderProfile::Generic,
        append_beta_query: false,
        header_overrides: HashMap::new(),
        wire_profile: AccountWireProfile::Default,
        tls_profile: AccountTlsProfile::Default,
        enabled: true,
        priority: 10,
        max_concurrent_requests: 10,
        raw_usage_source: Default::default(),
        usage_projection_mode: UsageProjectionMode::PassThrough,
        stream_response_mode: None,

        auto_disable_policy: AutoDisablePolicy::Inherit,
        pre_output_stream_retry_mode: StreamRetryMode::Inherit,
        auto_disabled: false,
        auto_disabled_reason: None,
        auto_disabled_at: None,
        auto_disabled_until: None,
        auto_disabled_last_error: None,
        model_mapping_mode: ModelMappingMode::PassthroughMapping,
        model_mapping_require_match: false,
        model_mapping_rules: Vec::new(),
        model_filter_mode: Default::default(),
        supported_models: Vec::new(),
        route_mode: RouteRuleMode::AllowAll,
        route_rules: Vec::new(),
        notes: None,
        created_at: now,
        updated_at: now,
    }
}

fn model_rule(source: &str, target: &str) -> ModelMappingRule {
    ModelMappingRule {
        enabled: true,
        source: source.to_string(),
        target: target.to_string(),
        kind: Default::default(),
        note: None,
    }
}

fn payload_ref(route: &DispatchRequest) -> &MessagesRequest {
    crate::platform::claude::request_cache::test_support::payload(&route.ctx.facts)
        .expect("typed test route payload")
}

fn payload_mut(route: &mut DispatchRequest) -> &mut MessagesRequest {
    crate::platform::claude::request_cache::test_support::payload_mut(&mut route.ctx.facts)
        .expect("typed test route payload")
}

fn refresh_test_route_derived_state(route: &mut DispatchRequest) {
    let request_input_tokens = count_external_route_input_tokens(payload_ref(route));
    route.request_input_tokens = request_input_tokens;
    route.effective_raw_body = Bytes::from(serde_json::to_vec(payload_ref(route)).unwrap());
    crate::platform::claude::request_cache::test_support::set_probe(
        &mut route.ctx.facts,
        Some(Arc::new(probe_raw_messages_body(&route.effective_raw_body))),
    );
    route.reset_preparation_cache();
}

fn replace_test_route_budget(route: &mut DispatchRequest, mut budget: Arc<InferenceAttemptBudget>) {
    Arc::get_mut(&mut budget)
        .expect("replacement test budget must be unique before sharing")
        .set_started_at(route.ctx.started_at().into());
    route.ctx.budget = budget;
}

fn test_request_context(
    original_body: &Bytes,
    effective_body: &Bytes,
    payload: Option<MessagesRequest>,
    endpoint: &str,
    request_id: &str,
    error_id: &str,
) -> RequestContext {
    RequestContext {
        facts: crate::platform::claude::request_cache::facts_from_parts(
            original_body,
            effective_body,
            payload,
            None,
            None,
            None,
            endpoint.to_string(),
        ),
        adapter: crate::platform::adapter(crate::platform::Platform::Claude),
        compiled_routes: Arc::new(crate::config::CompiledRoutes::default()),
        route_index: 0,
        endpoint: endpoint.to_string(),
        request_id: request_id.to_string(),
        error_id: error_id.to_string(),
        request_api_key_id: None,
        ingress_id: None,
        budget: Arc::new(InferenceAttemptBudget::new(4)),
    }
}

pub(crate) fn test_route(model: &str) -> DispatchRequest {
    let payload = test_payload(model);
    let request_input_tokens = count_external_route_input_tokens(&payload);
    let effective_raw_body = Bytes::from(serde_json::to_vec(&payload).unwrap());
    let ctx = test_request_context(
        &Bytes::new(),
        &effective_raw_body,
        Some(payload),
        "/claude/cc/v1/messages",
        "req_external_billing",
        "req_error_external_billing",
    );
    DispatchRequest {
        ctx,
        shaping: Arc::new(crate::shaping::policy::ResolvedShapingPolicy {
            zero_usage_repair: Default::default(),
            reported_usage: {
                let config = Config::default();
                ReportedUsageConfig {
                    default: config
                        .cache_policy_for_path("/claude/cc/v1/messages")
                        .policy
                        .reported_usage,
                }
            },
            prompt_cache_strategy_type: PromptCacheStrategyType::CurrentHighCache,
            prompt_cache_simulation_mode: PromptCacheSimulationMode::HighCache,
            prompt_cache_route_namespace: None,
            cache_ttl_mode: crate::config::CacheTtlMode::default(),
            prompt_cache_target_read_ratio: 0.98,
            prompt_cache_token_scale: 1.6,
            prompt_cache_max_simulated_input_tokens: 300_000,
            prompt_cache_cap_jitter_min_tokens: 12_000,
            prompt_cache_cap_jitter_max_tokens: 24_000,
            prompt_cache_scale_min_input_tokens: 20_000,
            prompt_cache_creation_control: PromptCacheCreationControlConfig::default(),
            prompt_cache_bounds: PromptCacheBounds::default(),
            prefix_tool_cache_policy: PrefixToolCachePolicy::default(),
            prefix_tool_plus_cache_policy: crate::config::PrefixToolPlusCachePolicy::default(),
            stable_segment_cache_policy: StableSegmentCachePolicy::default(),
            cache_hit_shaping_policy: crate::config::CacheHitShapingPolicy::disabled(),
        }),
        features: crate::dispatch::DispatchFeatureFlags {
            history_sanitize_enabled: false,
            payload_guard_external_enabled: true,
            payload_guard_initial_config: PayloadGuardConfig {
                enabled: true,
                max_bytes: 0,

                trim_history: false,
                shaping: crate::config::PayloadShapingConfig::default(),
            },
            payload_guard_retry_config: None,
        },
        effective_raw_body,
        preparation_cache: Arc::new(DispatchRequestPreparationCache::default()),
        raw_body: Bytes::new(),
        headers: HeaderMap::new(),
        client_model: None,
        request_input_tokens,
        resolution: crate::common::contracts::models::ModelResolutionOutcome {
            upstream_model: Some(model.to_string()),
            source: Some("exact_upstream".to_string()),
            note: None,
        },
        route_subtype: UsageRouteSubtype::Account,

        services: Arc::new(DispatchServices {
            prompt_cache: Arc::new(PromptCacheTracker::default()),
            prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
            model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
            pricing_catalog: Arc::new(PricingCatalog::new()),
            recorder: Arc::new(crate::usage::UsageRecorder::new(1)),
        }),
        stream_pre_output_hold: None,
        early_commit: None,
        first_token_latency_ms: Arc::new(AtomicU64::new(0)),
        latency_trace: Arc::new(ExternalLatencyTraceState::default()),
        payload_breakdown: None,
        payload_guard_report: None,
    }
}

fn raw_test_route(raw_body: &[u8]) -> DispatchRequest {
    let mut route = test_route("raw-placeholder");
    route.effective_raw_body = Bytes::copy_from_slice(raw_body);
    route.raw_body = route.effective_raw_body.clone();
    let raw_probe = Arc::new(probe_raw_messages_body(&route.effective_raw_body));
    let model_hint = raw_probe.model.clone();
    let stream_hint = raw_probe.stream;
    route.ctx.facts = crate::platform::claude::request_cache::facts_from_parts(
        &route.raw_body,
        &route.effective_raw_body,
        None,
        Some(raw_probe),
        model_hint,
        stream_hint,
        route.ctx.endpoint.clone(),
    );
    route.request_input_tokens = 0;
    route.resolution.upstream_model = None;
    route.resolution.source = None;
    route
}

fn test_payload(model: &str) -> MessagesRequest {
    MessagesRequest {
        model: model.to_string(),
        max_tokens: 8,
        messages: vec![Message {
            role: "user".to_string(),
            content: serde_json::json!("hello"),
        }],
        stream: false,
        // Marked like Claude Code's system prompt, so non-streaming shaping applies.
        system: Some(vec![SystemMessage {
            text: "You are a careful coding assistant. ".repeat(500),
            cache_control: Some(serde_json::json!({"type": "ephemeral"})),
        }]),
        tools: None,
        tool_choice: None,
        thinking: None,
        output_config: None,
        output_format: None,
        metadata: Some(Metadata {
            user_id: Some("user_test_account__session_external-projection-session".to_string()),
        }),
        stop_sequences: None,
    }
}

fn projection_context(
    route: &DispatchRequest,
    pool: &Account,
    uplift_percent: u32,
) -> Option<ExternalUsageProjectionContext> {
    projection_context_with_output_uplift(route, pool, uplift_percent, false, 10, 0, 0)
}

pub(super) fn projection_context_with_output_uplift(
    route: &DispatchRequest,
    pool: &Account,
    uplift_percent: u32,
    cost_floor_enabled: bool,
    cost_floor_margin_percent: u32,
    output_uplift_min_tokens: i32,
    output_uplift_percent: u32,
) -> Option<ExternalUsageProjectionContext> {
    build_external_usage_projection_context(
        route,
        pool,
        uplift_percent,
        cost_floor_enabled,
        cost_floor_margin_percent,
        output_uplift_min_tokens,
        output_uplift_percent,
    )
}

fn disable_path_output_postprocess(route: &mut DispatchRequest) {
    route.reported_usage.default.final_output_guard_enabled = false;
}

fn event_data_value(event: &[u8]) -> serde_json::Value {
    let text = std::str::from_utf8(event).expect("event utf8");
    text.lines()
        .find_map(|line| line.trim_start().strip_prefix("data:"))
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json.trim()).ok())
        .expect("event data json")
}

/// 构造一个无质量数据的调度候选（等价于冷启动/无样本状态）。
fn candidate(pool: Account, in_flight: u32, transient_failure_streak: u32) -> AccountCandidate {
    AccountCandidate {
        pool,
        in_flight,
        transient_failure_streak,
        quality: None,
    }
}

fn downstream_events_named<'a>(
    events: &'a [(String, serde_json::Value)],
    name: &str,
) -> Vec<&'a serde_json::Value> {
    events
        .iter()
        .filter(|(event, _)| event == name)
        .map(|(_, data)| data)
        .collect()
}

fn external_stream_route(
    request_id: impl Into<String>,
    error_id: impl Into<String>,
) -> (DispatchRequest, Arc<crate::usage::UsageRecorder>) {
    let recorder = Arc::new(crate::usage::UsageRecorder::new(16));
    let mut route = test_route("claude-sonnet-4-6");
    payload_mut(&mut route).stream = true;
    refresh_test_route_derived_state(&mut route);
    route.ctx.request_id = request_id.into();
    route.ctx.error_id = error_id.into();
    Arc::make_mut(&mut route.services).recorder = recorder.clone();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));
    (route, recorder)
}

fn early_commit_config_for_test() -> AccountsConfig {
    AccountsConfig {
        stream_idle_timeout_secs: 3,
        // 提前提交模式下这个超时不应该生效；设得很短以证明不会被切断。
        stream_first_output_timeout_secs: 1,
        ..external_stream_config_for_test()
    }
}

fn external_sse_error(message: &str) -> String {
    external_sse_event(
        "error",
        serde_json::json!({
            "type": "error",
            "error": {"type": "api_error", "message": message}
        }),
    )
}

fn external_stream_config_for_test() -> AccountsConfig {
    AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 8,
        retry_max_attempts: 2,
        same_pool_retry_count: 0,
        stream_idle_timeout_secs: 1,
        protocol_error_cooldown_secs: 1,
        network_error_cooldown_secs: 1,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    }
}

fn external_stream_success_steps(
    message_id: &str,
    text: &str,
    input_tokens: i32,
    output_tokens: i32,
) -> Vec<ExternalStreamFakeStep> {
    vec![
        ExternalStreamFakeStep::chunk(external_sse_message_start(message_id, input_tokens)),
        ExternalStreamFakeStep::chunk(external_sse_text_start()),
        ExternalStreamFakeStep::chunk(external_sse_text_delta(text)),
        ExternalStreamFakeStep::chunk(external_sse_text_stop()),
        ExternalStreamFakeStep::chunk(external_sse_message_delta(input_tokens, output_tokens)),
        ExternalStreamFakeStep::chunk(external_sse_message_stop()),
    ]
}

async fn forward_early_commit(
    manager: &DispatchManager,
    config: AccountsConfig,
    route: DispatchRequest,
) -> Response {
    match timeout(
        Duration::from_secs(10),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("early-commit dispatch must return immediately")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("early-commit mode must always answer with a committed SSE stream: {error:?}")
        }
    }
}

/// 按 SSE 事件拆分下游响应，返回 (事件名, data JSON)。
fn parse_downstream_sse(body: &str) -> Vec<(String, serde_json::Value)> {
    body.split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .map(|block| {
            let mut name = String::new();
            let mut data = serde_json::Value::Null;
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("event:") {
                    name = value.trim().to_string();
                } else if let Some(value) = line.strip_prefix("data:") {
                    data = serde_json::from_str(value.trim()).unwrap_or(serde_json::Value::Null);
                }
            }
            (name, data)
        })
        .collect()
}

fn usage_record_for_request(
    recorder: &crate::usage::UsageRecorder,
    request_id: &str,
) -> UsageRecord {
    let result = recorder.query(UsageRecordQuery {
        request_id: Some(request_id.to_string()),
        ..UsageRecordQuery::default()
    });
    assert_eq!(result.records.len(), 1, "usage record for {request_id}");
    result.records[0].clone()
}

async fn wait_for_usage_record(
    recorder: &crate::usage::UsageRecorder,
    request_id: &str,
) -> UsageRecord {
    for _ in 0..100 {
        let result = recorder.query(UsageRecordQuery {
            request_id: Some(request_id.to_string()),
            ..UsageRecordQuery::default()
        });
        if let Some(record) = result.records.into_iter().next() {
            return record;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("usage record for {request_id} was not written");
}

/// 调用方请求的模型和上游实际返回的模型不一致（账号映射、模型目录兜底或上游自己换了模型）时，
/// 返回给调用方的 `model` 必须是调用方请求的原值，不能漏出上游模型。
const CLIENT_REQUESTED_MODEL: &str = "claude-fable-5-2";

fn zero_repair_pool() -> Account {
    let mut pool = test_pool("http://pool.example.com", false);
    pool.usage_projection_mode = UsageProjectionMode::CurrentPathPolicy;
    pool
}

const ZERO_USAGE_REPLY_TEXT: &str =
    "Distributed consensus lets replicas agree on one ordered log even when some nodes fail.";

mod capacity;
mod failover;
mod health;
mod lease;
mod record;
mod selection;
mod stream;

#[path = "../../platform/claude/tests/errors.rs"]
mod claude_errors;
#[path = "../../platform/claude/tests/stream.rs"]
mod claude_stream;
#[path = "../../platform/claude/tests/upstream.rs"]
mod claude_upstream;
#[path = "../../platform/claude/tests/usage.rs"]
mod claude_usage;
#[path = "../../shaping/tests/projection.rs"]
mod shaping_projection;

// Add once to src/dispatch/tests/mod.rs, next to shaping_projection.
mod gemini_shaping_g4;

mod gemini_g4;

mod model_admission;
mod platform_strategy_binding;
mod single_platform_routes;
