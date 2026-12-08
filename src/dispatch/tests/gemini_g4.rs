use super::*;
use crate::usage::UsageRecorder;
use axum::{Router, extract::State, response::IntoResponse};
use tower::ServiceExt;

const DOWNSTREAM_KEY: &str = "g4-router-client-key";
const REQUEST_BODY: &[u8] = br#" { "contents" : [{"role":"user","parts":[{"text":"hello"}]}], "generationConfig":{"temperature":0.5} } "#;

#[derive(Clone)]
pub(super) struct Reply {
    status: StatusCode,
    content_type: &'static str,
    chunks: Vec<(Duration, Bytes)>,
}

impl Reply {
    pub(super) fn json(value: serde_json::Value) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "application/json",
            chunks: vec![(Duration::ZERO, Bytes::from(value.to_string()))],
        }
    }
    pub(super) fn sse(parts: Vec<(Duration, serde_json::Value)>) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "text/event-stream",
            chunks: parts
                .into_iter()
                .map(|(delay, value)| (delay, Bytes::from(format!("data: {value}\n\n"))))
                .collect(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Captured {
    pub(super) uri: axum::http::Uri,
    pub(super) headers: HeaderMap,
    pub(super) body: Bytes,
}

pub(super) struct MockUpstream {
    pub(super) base_url: String,
    requests: Arc<SyncMutex<Vec<Captured>>>,
    dropped_bodies: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

struct MockBodyDrop(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for MockBodyDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for MockUpstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockUpstream {
    pub(super) async fn start(reply: Reply) -> Self {
        #[derive(Clone)]
        struct MockState {
            reply: Reply,
            requests: Arc<SyncMutex<Vec<Captured>>>,
            dropped_bodies: Arc<std::sync::atomic::AtomicUsize>,
        }
        async fn receive(
            State(state): State<MockState>,
            request: axum::extract::Request,
        ) -> Response {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
            state.requests.lock().push(Captured {
                uri: parts.uri,
                headers: parts.headers,
                body,
            });
            let chunks = state.reply.chunks.clone();
            let stream = futures::stream::unfold(
                (
                    chunks.into_iter(),
                    MockBodyDrop(state.dropped_bodies.clone()),
                ),
                |(mut chunks, drop_guard)| async move {
                    let (delay, bytes) = chunks.next()?;
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    Some((
                        Ok::<Bytes, std::convert::Infallible>(bytes),
                        (chunks, drop_guard),
                    ))
                },
            );
            (
                state.reply.status,
                [(header::CONTENT_TYPE, state.reply.content_type)],
                axum::body::Body::from_stream(stream),
            )
                .into_response()
        }
        let requests = Arc::new(SyncMutex::new(Vec::new()));
        let dropped_bodies = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = Router::new().fallback(receive).with_state(MockState {
            reply,
            requests: requests.clone(),
            dropped_bodies: dropped_bodies.clone(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base_url: format!("http://{address}"),
            requests,
            dropped_bodies,
            task,
        }
    }
    pub(super) fn requests(&self) -> Vec<Captured> {
        self.requests.lock().clone()
    }
}

fn success(text: &str) -> serde_json::Value {
    serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]},"finishReason":"STOP"}],"modelVersion":"upstream-test","usageMetadata":{"promptTokenCount":20,"cachedContentTokenCount":4,"candidatesTokenCount":3,"totalTokenCount":23}})
}

fn text_delta(text: &str) -> serde_json::Value {
    serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]}}],"modelVersion":"upstream-test"})
}

async fn create_gemini_pool(
    postgres: &PostgresStore,
    name: &str,
    server: &MockUpstream,
    priority: i32,
    auth: AccountAuthType,
    key: &str,
) -> Account {
    let mut request = create_pool_request(name, priority, true);
    request.platform = Platform::Gemini;
    request.base_url = server.base_url.clone();
    request.api_key = key.into();
    request.auth_type = auth;
    request.max_concurrent_requests = 4;
    request.model_filter_mode = crate::common::contracts::models::ModelFilterMode::Allowlist;
    request.supported_models = vec!["gemini-test".into()];
    request.usage_projection_mode = UsageProjectionMode::PassThrough;
    request.pre_output_stream_retry_mode = StreamRetryMode::Enabled;
    postgres.create_account(request).await.unwrap()
}

fn router(
    manager: DispatchManager,
    recorder: Arc<UsageRecorder>,
    pricing: Arc<crate::billing::catalog::PricingCatalog>,
) -> Router {
    let mut config = Config::default();
    config.accounts.enabled = true;
    config.accounts.dispatch_max_wait_secs = 3;
    config.accounts.retry_max_attempts = 3;
    config.accounts.same_pool_retry_count = 0;
    config.accounts.stream_pre_output_retry_enabled = true;
    config.accounts.stream_first_output_timeout_secs = 2;
    config.accounts.stream_idle_timeout_secs = 2;
    config.route_features.defaults.return_request_model = true;
    // Gemini 路由在 /gemini 命名空间下，这里的请求都走 /gemini/cc。
    config.routes.route_mut("/gemini/cc").reported_usage =
        Some(ReportedUsagePathPolicy::disabled());
    crate::gateway::router::create_router(crate::gateway::router::AnthropicRouterDependencies {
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
        pricing_catalog: pricing,
        model_capabilities: Arc::new(
            crate::models::catalog::ModelCapabilitiesCatalog::unrestricted(),
        ),
        account_manager: Some(Arc::new(manager)),
    })
}

pub(super) async fn send(
    app: Router,
    path: &str,
    content_type: &str,
    body: &[u8],
) -> (StatusCode, HeaderMap, Bytes) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, content_type)
        .body(axum::body::Body::from(body.to_vec()))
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

pub(super) fn sse_values(body: &Bytes) -> Vec<serde_json::Value> {
    std::str::from_utf8(body)
        .unwrap()
        .split("\n\n")
        .filter_map(|event| event.lines().find_map(|line| line.strip_prefix("data: ")))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

#[tokio::test]
async fn gemini_router_three_account_auth_modes_keep_body_bytes_url_version_and_query_key_isolation()
 {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for (index, auth) in [
        AccountAuthType::XGoogApiKey,
        AccountAuthType::Bearer,
        AccountAuthType::QueryKey,
    ]
    .into_iter()
    .enumerate()
    {
        let upstream = MockUpstream::start(Reply::json(success("ok"))).await;
        let key = format!("owned-upstream-{index}");
        let pool = create_gemini_pool(
            &postgres,
            &format!("gemini-auth-{index}"),
            &upstream,
            1,
            auth,
            &key,
        )
        .await;
        manager.invalidate_static_pool_snapshot();
        let recorder = Arc::new(UsageRecorder::new(16));
        let app = router(
            manager.clone(),
            recorder.clone(),
            Arc::new(crate::billing::catalog::PricingCatalog::new()),
        );
        let version = if index == 1 { "v1" } else { "v1beta" };
        let path = format!(
            "/gemini/cc/{version}/models/Gemini-Test:generateContent?key={DOWNSTREAM_KEY}&trace=kept"
        );
        let (status, headers, body) = send(app, &path, "application/json", REQUEST_BODY).await;
        assert_eq!(status, StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["modelVersion"], "Gemini-Test");
        let sent = upstream.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].uri.path(),
            format!("/{version}/models/gemini-test:generateContent")
        );
        assert_eq!(sent[0].body.as_ref(), REQUEST_BODY);
        let query = url::form_urlencoded::parse(sent[0].uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect::<BTreeMap<_, _>>();
        assert_eq!(query.get("trace").map(String::as_str), Some("kept"));
        assert!(!sent[0].uri.to_string().contains(DOWNSTREAM_KEY));
        assert!(!sent[0].headers.contains_key("x-api-key"));
        match auth {
            AccountAuthType::XGoogApiKey => {
                assert_eq!(sent[0].headers["x-goog-api-key"], key);
                assert!(!sent[0].headers.contains_key(header::AUTHORIZATION));
                assert!(!query.contains_key("key"));
            }
            AccountAuthType::Bearer => {
                assert_eq!(
                    sent[0].headers[header::AUTHORIZATION],
                    format!("Bearer {key}")
                );
                assert!(!sent[0].headers.contains_key("x-goog-api-key"));
                assert!(!query.contains_key("key"));
            }
            AccountAuthType::QueryKey => {
                assert_eq!(query.get("key"), Some(&key));
                assert!(!sent[0].headers.contains_key(header::AUTHORIZATION));
                assert!(!sent[0].headers.contains_key("x-goog-api-key"));
            }
            AccountAuthType::XApiKey => unreachable!(),
        }
        let request_id = headers["request-id"].to_str().unwrap();
        let usage = wait_for_usage_record(&recorder, request_id).await;
        assert_eq!(usage.platform, Platform::Gemini);
        assert_eq!(usage.model, "gemini-test");
        assert_eq!(
            usage.endpoint,
            format!("/gemini/cc/{version}/models/{{model}}:generateContent")
        );
        assert_eq!(usage.cache_creation_input_tokens, 0);
        postgres.soft_delete_account(pool.id).await.unwrap();
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_nonstream_uses_platform_price_and_never_selects_claude_same_model_pool() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let wrong = MockUpstream::start(Reply::json(success("wrong-platform"))).await;
    let mut original = success("gemini-only");
    original["usageMetadata"]["thoughtsTokenCount"] = serde_json::json!(0);
    original["usageMetadata"]["promptTokensDetails"] =
        serde_json::json!([{"modality":"TEXT","tokenCount":20}]);
    let original_usage = original["usageMetadata"].clone();
    let right = MockUpstream::start(Reply::json(original)).await;
    let mut claude = create_pool_request("claude-same-name", 0, true);
    claude.base_url = wrong.base_url.clone();
    claude.supported_models = vec!["gemini-test".into()];
    postgres.create_account(claude).await.unwrap();
    create_gemini_pool(
        &postgres,
        "gemini-price",
        &right,
        10,
        AccountAuthType::XGoogApiKey,
        "upstream-key",
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let pricing = Arc::new(crate::billing::catalog::PricingCatalog::new());
    let price = |input, output, read| crate::common::contracts::pricing::ModelPricing {
        input_cost_per_token: input,
        output_cost_per_token: output,
        cache_read_input_token_cost: read,
        ..Default::default()
    };
    pricing
        .upsert_manual_price_for_platform(Platform::Claude, "gemini-test", price(0.1, 0.2, 0.03))
        .unwrap();
    pricing
        .upsert_manual_price_for_platform(
            Platform::Gemini,
            "gemini-test",
            price(0.000001, 0.000002, 0.0000002),
        )
        .unwrap();
    let recorder = Arc::new(UsageRecorder::new(16));
    let (status, headers, body) = send(
        router(manager, recorder.clone(), pricing),
        &format!("/gemini/cc/v1beta/models/gemini-test:generateContent?key={DOWNSTREAM_KEY}"),
        "application/json",
        REQUEST_BODY,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(std::str::from_utf8(&body).unwrap().contains("gemini-only"));
    assert!(wrong.requests().is_empty());
    assert_eq!(right.requests().len(), 1);
    let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
    assert_eq!(usage.platform, Platform::Gemini);
    assert_eq!(usage.id, headers["request-id"].to_str().unwrap());
    assert_eq!(usage.cache_creation_input_tokens, 0);
    assert_eq!(usage.raw_upstream_usage.as_ref(), Some(&original_usage));
    assert_eq!(
        serde_json::to_value(&usage).unwrap()["rawUpstreamUsage"],
        original_usage
    );
    let raw_usage = usage.raw_usage.expect("raw upstream usage captured");
    assert_eq!(raw_usage.total_input_tokens, 20);
    assert_eq!(raw_usage.input_tokens, 16);
    assert_eq!(usage.compat_input_tokens, 16);
    assert_eq!(usage.cache_read_input_tokens, 4);
    assert_eq!(usage.output_tokens, 3);
    let expected = 16.0 * 0.000001 + 4.0 * 0.0000002 + 3.0 * 0.000002;
    assert!(
        (usage.original_cost_usd - expected).abs() < 1e-12,
        "{} != {expected}",
        usage.original_cost_usd
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_stream_sse_and_array_use_real_encoder_with_terminal_usage() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for (index, alt) in ["&alt=sse", ""].into_iter().enumerate() {
        let upstream = MockUpstream::start(Reply::sse(vec![
            (Duration::ZERO, text_delta("hello")),
            (Duration::from_millis(30), success("done")),
        ]))
        .await;
        let pool = create_gemini_pool(
            &postgres,
            &format!("gemini-framing-{index}"),
            &upstream,
            1,
            AccountAuthType::XGoogApiKey,
            "stream-key",
        )
        .await;
        manager.invalidate_static_pool_snapshot();
        let recorder = Arc::new(UsageRecorder::new(16));
        let path = format!(
            "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}{alt}"
        );
        let (status, headers, body) = send(
            router(
                manager.clone(),
                recorder.clone(),
                Arc::new(crate::billing::catalog::PricingCatalog::new()),
            ),
            &path,
            "application/json",
            REQUEST_BODY,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let values = if alt.is_empty() {
            assert!(
                headers[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("application/json")
            );
            serde_json::from_slice::<Vec<serde_json::Value>>(&body).unwrap()
        } else {
            assert!(
                headers[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("text/event-stream")
            );
            sse_values(&body)
        };
        assert_eq!(values.len(), 2);
        assert_eq!(
            values[0]["candidates"][0]["content"]["parts"][0]["text"],
            "hello"
        );
        assert_eq!(values[1]["candidates"][0]["finishReason"], "STOP");
        assert_eq!(values[1]["usageMetadata"]["promptTokenCount"], 20);
        assert!(
            values
                .iter()
                .all(|value| value["modelVersion"] == "gemini-test")
        );
        let sent = upstream.requests();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].uri.query().unwrap().contains("alt=sse"));
        let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert!(usage.stream);
        assert_eq!(usage.platform, Platform::Gemini);
        assert_eq!(usage.cache_creation_input_tokens, 0);
        assert_eq!(usage.output_tokens, 3);
        assert_eq!(
            usage.raw_upstream_usage,
            Some(success("done")["usageMetadata"].clone())
        );
        postgres.soft_delete_account(pool.id).await.unwrap();
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_suppresses_upstream_comments_without_changing_text_usage_or_public_error() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for alt in ["", "&alt=sse"] {
        for fail in [false, true] {
            let text = text_delta("visible");
            let last = if fail {
                serde_json::json!({"error":{"code":403,"message":"private failure"}})
            } else {
                success("done")
            };
            let mut reply = Reply::sse(Vec::new());
            reply.chunks = vec![
                (
                    Duration::ZERO,
                    Bytes::from_static(b": g7 synthetic keepalive\r\n\r\n"),
                ),
                (
                    Duration::ZERO,
                    Bytes::from(format!(": attached comment\ndata: {text}\n\n")),
                ),
                (Duration::ZERO, Bytes::from_static(b": between\n\n")),
                (
                    Duration::from_millis(20),
                    Bytes::from(format!(": final comment\ndata: {last}\n\n")),
                ),
            ];
            let upstream = MockUpstream::start(reply).await;
            let pool = create_gemini_pool(
                &postgres,
                &format!("g7-no-comments-{fail}-{alt}"),
                &upstream,
                1,
                AccountAuthType::XGoogApiKey,
                "up-key",
            )
            .await;
            manager.invalidate_static_pool_snapshot();
            let recorder = Arc::new(UsageRecorder::new(16));
            let path = format!(
                "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}{alt}"
            );
            let (status, headers, body) = send_stream_with_body_deadline(
                router(
                    manager.clone(),
                    recorder.clone(),
                    Arc::new(crate::billing::catalog::PricingCatalog::new()),
                ),
                &path,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let rendered = std::str::from_utf8(&body).unwrap();
            assert!(!rendered.lines().any(|line| line.starts_with(':')));
            assert!(!rendered.contains("synthetic keepalive"));
            assert!(!rendered.contains("attached comment"));
            let request_id = headers["request-id"].to_str().unwrap();
            let mut expected_text = text.clone();
            expected_text["modelVersion"] = serde_json::json!("gemini-test");
            let expected_last = if fail {
                expected_public_stream_error(request_id)
            } else {
                let mut value = last;
                value["modelVersion"] = serde_json::json!("gemini-test");
                value
            };
            assert_eq!(
                stream_values(&body, alt),
                vec![expected_text, expected_last]
            );
            let usage = wait_for_usage_record(&recorder, request_id).await;
            if fail {
                assert_eq!(usage.status, UsageRecordStatus::StreamError);
                assert_eq!(usage.public_error_status_code, Some(503));
            } else {
                assert_eq!(usage.status, UsageRecordStatus::Success);
                assert_eq!(usage.billable_input_tokens, 16);
                assert_eq!(usage.cache_read_input_tokens, 4);
                assert_eq!(usage.cache_creation_input_tokens, 0);
                assert_eq!(usage.output_tokens, 3);
            }
            assert_released_stream(&manager, pool.id, &upstream).await;
            postgres.soft_delete_account(pool.id).await.unwrap();
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_incomplete_eof_fragments_cannot_swallow_the_fixed_public_error() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for alt in ["", "&alt=sse"] {
        for (index, fragment) in [
            &b": tail"[..],
            &b": tail\r"[..],
            &b": tail\n"[..],
            &b"data: {\"candidates\":["[..],
        ]
        .into_iter()
        .enumerate()
        {
            let mut reply = Reply::sse(vec![(Duration::ZERO, text_delta("visible"))]);
            reply
                .chunks
                .push((Duration::from_millis(20), Bytes::copy_from_slice(fragment)));
            let upstream = MockUpstream::start(reply).await;
            let pool = create_gemini_pool(
                &postgres,
                &format!("g7-eof-fragment-{index}-{alt}"),
                &upstream,
                1,
                AccountAuthType::XGoogApiKey,
                "up-key",
            )
            .await;
            manager.invalidate_static_pool_snapshot();
            let recorder = Arc::new(UsageRecorder::new(16));
            let path = format!(
                "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}{alt}"
            );
            let (status, headers, body) = send_stream_with_body_deadline(
                router(
                    manager.clone(),
                    recorder.clone(),
                    Arc::new(crate::billing::catalog::PricingCatalog::new()),
                ),
                &path,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let request_id = headers["request-id"].to_str().unwrap();
            let mut expected_text = text_delta("visible");
            expected_text["modelVersion"] = serde_json::json!("gemini-test");
            assert_eq!(
                stream_values(&body, alt),
                vec![expected_text, expected_public_stream_error(request_id)],
                "framing {alt}, EOF fragment {fragment:?}"
            );
            let rendered = std::str::from_utf8(&body).unwrap();
            assert!(!rendered.contains(": tail"));
            assert!(!rendered.lines().any(|line| line.starts_with(':')));
            let usage = wait_for_usage_record(&recorder, request_id).await;
            assert_eq!(usage.status, UsageRecordStatus::StreamError);
            assert_eq!(usage.public_error_status_code, Some(503));
            assert_eq!(usage.external_attempts.len(), 1);
            assert_released_stream(&manager, pool.id, &upstream).await;
            postgres.soft_delete_account(pool.id).await.unwrap();
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_preoutput_error_or_eof_fails_over_without_leaking_prefix() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for (index, fail_with_error) in [true, false].into_iter().enumerate() {
        let mut prefix = Reply::sse(vec![]);
        prefix.chunks.push((
            Duration::ZERO,
            Bytes::from_static(
                b": private-prefix\n\ndata: {\"usageMetadata\":{\"promptTokenCount\":99}}\n\n",
            ),
        ));
        if fail_with_error {
            prefix.chunks.push((
                Duration::from_millis(20),
                Bytes::from_static(
                    b"data: {\"error\":{\"code\":503,\"message\":\"private preoutput\"}}\n\n",
                ),
            ));
        }
        let failing = MockUpstream::start(prefix).await;
        let healthy =
            MockUpstream::start(Reply::sse(vec![(Duration::ZERO, success("recovered"))])).await;
        let a = create_gemini_pool(
            &postgres,
            &format!("gemini-pre-a-{index}"),
            &failing,
            1,
            AccountAuthType::XGoogApiKey,
            "a-key",
        )
        .await;
        let b = create_gemini_pool(
            &postgres,
            &format!("gemini-pre-b-{index}"),
            &healthy,
            10,
            AccountAuthType::XGoogApiKey,
            "b-key",
        )
        .await;
        manager.invalidate_static_pool_snapshot();
        let recorder = Arc::new(UsageRecorder::new(16));
        let (status, _, body) = send(
            router(
                manager.clone(),
                recorder,
                Arc::new(crate::billing::catalog::PricingCatalog::new()),
            ),
            &format!(
                "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}"
            ),
            "application/json",
            REQUEST_BODY,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let text = std::str::from_utf8(&body).unwrap();
        assert!(!text.contains("private-prefix"));
        assert!(!text.contains("private preoutput"));
        let values: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(values.len(), 1);
        assert_eq!(
            values[0]["candidates"][0]["content"]["parts"][0]["text"],
            "recovered"
        );
        assert_eq!(failing.requests().len(), 1);
        assert_eq!(healthy.requests().len(), 1);
        postgres.soft_delete_account(a.id).await.unwrap();
        postgres.soft_delete_account(b.id).await.unwrap();
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_postoutput_error_is_fixed_google_and_closes_array_once() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = MockUpstream::start(Reply::sse(vec![
        (Duration::ZERO, text_delta("visible")),
        (
            Duration::from_millis(60),
            serde_json::json!({"error":{"code":403,"message":"private project secret"}}),
        ),
    ]))
    .await;
    create_gemini_pool(
        &postgres,
        "gemini-post-error",
        &upstream,
        1,
        AccountAuthType::XGoogApiKey,
        "up-key",
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(16));
    let (status, headers, body) = send(
        router(
            manager,
            recorder.clone(),
            Arc::new(crate::billing::catalog::PricingCatalog::new()),
        ),
        &format!("/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}"),
        "application/json",
        REQUEST_BODY,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let values: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
    assert_eq!(values.len(), 2);
    assert_eq!(values[1]["error"]["code"], 503);
    assert_eq!(values[1]["error"]["status"], "UNAVAILABLE");
    let message = values[1]["error"]["message"].as_str().unwrap();
    assert!(!message.contains("private project"));
    assert!(message.ends_with(&format!(
        "(error id: {})",
        headers["request-id"].to_str().unwrap()
    )));
    assert_eq!(upstream.requests().len(), 1);
    assert_eq!(body.last(), Some(&b']'));
    let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
    assert_eq!(usage.platform, Platform::Gemini);
    assert_eq!(usage.public_error_status_code, Some(503));
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_invalid_json_is400_without_dispatching_or_requiring_accounts() {
    let recorder = Arc::new(UsageRecorder::new(16));
    let mut config = Config::default();
    config.routes.route_mut("/gemini/cc");
    let app = crate::gateway::router::create_router(
        crate::gateway::router::AnthropicRouterDependencies {
            runtime: crate::config::runtime::RuntimeConfigStore::new(config, None),
            request_api_keys: Arc::new(crate::common::auth::RequestApiKeyStore::new([
                DOWNSTREAM_KEY,
            ])),
            request_admission: Arc::new(
                crate::gateway::admission::RequestAdmissionController::new(
                    crate::config::RequestAdmissionConfig::disabled(),
                ),
            ),
            usage_recorder: recorder.clone(),
            prompt_cache: Arc::new(crate::shaping::tracker::PromptCacheTracker::default()),
            prompt_cache_creation_controller: Arc::new(
                crate::shaping::creation_control::PromptCacheCreationController::default(),
            ),
            pricing_catalog: Arc::new(crate::billing::catalog::PricingCatalog::new()),
            model_capabilities: Arc::new(
                crate::models::catalog::ModelCapabilitiesCatalog::unrestricted(),
            ),
            account_manager: None,
        },
    );
    for body in [b"{invalid".as_slice(), b"[]".as_slice()] {
        let (status, headers, body) = send(
            app.clone(),
            &format!("/gemini/cc/v1beta/models/gemini-test:generateContent?key={DOWNSTREAM_KEY}"),
            "application/json",
            body,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(headers["x-should-retry"], "false");
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"]["status"], "INVALID_ARGUMENT");
        assert!(value.get("request_id").is_none());
    }
    let records = recorder.query(UsageRecordQuery::default()).records;
    assert!(
        records
            .iter()
            .all(|record| record.platform == Platform::Gemini
                && record.error_status_code == Some(400))
    );
}

#[tokio::test]
async fn gemini_router_account_model_mapping_rewrites_only_top_model_span_and_upstream_url() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = MockUpstream::start(Reply::json(success("mapped"))).await;
    let mut request = create_pool_request("gemini-mapped", 1, true);
    request.platform = Platform::Gemini;
    request.base_url = format!("{}/proxy/v1", upstream.base_url);
    request.api_key = "mapped-upstream-key".into();
    request.auth_type = AccountAuthType::XGoogApiKey;
    request.model_mapping_mode = ModelMappingMode::PassthroughMapping;
    request.model_mapping_rules = vec![ModelMappingRule {
        enabled: true,
        source: "gemini-test".into(),
        target: "gemini-target".into(),
        kind: Default::default(),
        note: None,
    }];
    request.supported_models = vec!["gemini-test".into(), "gemini-target".into()];
    request.model_filter_mode = crate::common::contracts::models::ModelFilterMode::Allowlist;
    postgres.create_account(request).await.unwrap();
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(16));
    let raw = br#" { "model" : "models/gemini-test", "contents" : [{"parts":[{"text":"model: models/gemini-test"}]}], "extra" : 9 } "#;
    let expected = br#" { "model" : "models/gemini-target", "contents" : [{"parts":[{"text":"model: models/gemini-test"}]}], "extra" : 9 } "#;
    let (status, headers, body) = send(
        router(
            manager,
            recorder.clone(),
            Arc::new(crate::billing::catalog::PricingCatalog::new()),
        ),
        &format!("/gemini/cc/v1beta/models/gemini-test:generateContent?key={DOWNSTREAM_KEY}"),
        "application/json",
        raw,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sent = upstream.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].uri.path(),
        "/proxy/v1/models/gemini-target:generateContent"
    );
    assert_eq!(sent[0].body.as_ref(), expected);
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["modelVersion"], "gemini-test");
    let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
    assert_eq!(usage.model, "gemini-test");
    assert_eq!(
        usage.external_outbound_model.as_deref(),
        Some("gemini-target")
    );
    assert_eq!(
        usage.upstream_response_model.as_deref(),
        Some("upstream-test")
    );
    postgres.drop_test_schema().await.unwrap();
}

// Append in gemini_g4.rs after the main adopts and implements HTTP415 INVALID_ARGUMENT.
#[tokio::test]
async fn gemini_router_non_json_content_type_rejects415_before_any_account_lookup() {
    let recorder = Arc::new(UsageRecorder::new(8));
    let mut config = Config::default();
    config.routes.route_mut("/gemini/cc");
    let app = crate::gateway::router::create_router(
        crate::gateway::router::AnthropicRouterDependencies {
            runtime: crate::config::runtime::RuntimeConfigStore::new(config, None),
            request_api_keys: Arc::new(crate::common::auth::RequestApiKeyStore::new([
                DOWNSTREAM_KEY,
            ])),
            request_admission: Arc::new(
                crate::gateway::admission::RequestAdmissionController::new(
                    crate::config::RequestAdmissionConfig::disabled(),
                ),
            ),
            usage_recorder: recorder.clone(),
            prompt_cache: Arc::new(crate::shaping::tracker::PromptCacheTracker::default()),
            prompt_cache_creation_controller: Arc::new(
                crate::shaping::creation_control::PromptCacheCreationController::default(),
            ),
            pricing_catalog: Arc::new(crate::billing::catalog::PricingCatalog::new()),
            model_capabilities: Arc::new(
                crate::models::catalog::ModelCapabilitiesCatalog::unrestricted(),
            ),
            account_manager: None,
        },
    );
    let (status, headers, body) = send(
        app,
        &format!("/gemini/cc/v1beta/models/gemini-test:generateContent?key={DOWNSTREAM_KEY}"),
        "text/plain",
        REQUEST_BODY,
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(headers["x-should-retry"], "false");
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["code"], 415);
    assert_eq!(value["error"]["status"], "INVALID_ARGUMENT");
    assert!(
        recorder
            .query(UsageRecordQuery::default())
            .records
            .iter()
            .all(|r| r.error_status_code == Some(415))
    );
}

/// 同 `send`，响应体上限放到 64 MiB：带图片的响应有好几 MB。
/// 等待时间放得很宽：调试构建下十几 MB 的 JSON 要反复解析，慢机器上要几十秒。
async fn send_large(app: Router, path: &str) -> (StatusCode, HeaderMap, Bytes) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(REQUEST_BODY))
        .unwrap();
    let response = timeout(Duration::from_secs(180), app.oneshot(request))
        .await
        .expect("router headers deadline")
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = timeout(
        Duration::from_secs(180),
        axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024),
    )
    .await
    .expect("router body deadline")
    .unwrap();
    (status, headers, body)
}

fn image_usage() -> serde_json::Value {
    serde_json::json!({"promptTokenCount":23,"candidatesTokenCount":1448,"totalTokenCount":1471})
}

/// 图片是流里的单个大事件（实测一张 1024×1024 的图连同签名约 1.5 MB），超过 Claude 流用的 1 MiB 事件上限。
/// 图在第一个事件里（首个输出之前缓冲的路径）和排在文字之后（已经开始输出的路径）两种顺序，
/// SSE 和数组两种输出，都要原样送到，用量照常记录。
#[tokio::test]
async fn gemini_router_stream_passes_multi_megabyte_inline_image_events() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let image_data = "QUJD".repeat(600 * 1024);
    let image = serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"inlineData":{"mimeType":"image/jpeg","data":image_data},"thoughtSignature":"c2ln"}]}}],"modelVersion":"upstream-test"});
    let done = serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":""}]},"finishReason":"STOP"}],"modelVersion":"upstream-test","usageMetadata":image_usage()});
    let mut run = 0;
    for image_first in [true, false] {
        for alt in ["&alt=sse", ""] {
            run += 1;
            let mut wire = Vec::new();
            if !image_first {
                wire.extend_from_slice(
                    format!("data: {}\n\n", text_delta("here is the image")).as_bytes(),
                );
            }
            wire.extend_from_slice(format!("data: {image}\n\n").as_bytes());
            wire.extend_from_slice(format!("data: {done}\n\n").as_bytes());
            assert!(wire.len() > 2 * 1024 * 1024);
            // 上游按 16 KiB 一块发：图片事件要一百多块才收齐。
            let mut reply = Reply::sse(vec![]);
            reply.chunks = wire
                .chunks(16 * 1024)
                .map(|chunk| (Duration::ZERO, Bytes::copy_from_slice(chunk)))
                .collect();
            let upstream = MockUpstream::start(reply).await;
            let pool = create_gemini_pool(
                &postgres,
                &format!("gemini-image-stream-{run}"),
                &upstream,
                1,
                AccountAuthType::XGoogApiKey,
                "image-key",
            )
            .await;
            manager.invalidate_static_pool_snapshot();
            let recorder = Arc::new(UsageRecorder::new(16));
            let path = format!(
                "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}{alt}"
            );
            let (status, headers, body) = send_large(
                router(
                    manager.clone(),
                    recorder.clone(),
                    Arc::new(crate::billing::catalog::PricingCatalog::new()),
                ),
                &path,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "image_first={image_first} alt={alt:?}"
            );
            let values = stream_values(&body, alt);
            let image_index = usize::from(!image_first);
            assert_eq!(
                values.len(),
                image_index + 2,
                "image_first={image_first} alt={alt:?}"
            );
            let part = &values[image_index]["candidates"][0]["content"]["parts"][0];
            assert_eq!(part["inlineData"]["mimeType"], "image/jpeg");
            assert!(part["inlineData"]["data"].as_str().unwrap() == image_data);
            assert_eq!(part["thoughtSignature"], "c2ln");
            let last = values.last().unwrap();
            assert_eq!(last["candidates"][0]["finishReason"], "STOP");
            assert_eq!(last["usageMetadata"]["candidatesTokenCount"], 1448);
            let usage =
                wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
            assert!(usage.stream);
            assert_eq!(usage.output_tokens, 1448);
            assert_eq!(usage.raw_upstream_usage, Some(image_usage()));
            postgres.soft_delete_account(pool.id).await.unwrap();
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

/// 非流式响应里的大图可以超过 Claude 用的 16 MiB 响应上限。
#[tokio::test]
async fn gemini_router_nonstream_passes_an_inline_image_body_above_sixteen_mebibytes() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let image_data = "QUJD".repeat(4_200_000);
    let upstream = MockUpstream::start(Reply::json(serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"inlineData":{"mimeType":"image/png","data":image_data}}]},"finishReason":"STOP"}],"modelVersion":"upstream-test","usageMetadata":image_usage()}))).await;
    let pool = create_gemini_pool(
        &postgres,
        "gemini-image-nonstream",
        &upstream,
        1,
        AccountAuthType::XGoogApiKey,
        "image-key",
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(16));
    let (status, headers, body) = send_large(
        router(
            manager.clone(),
            recorder.clone(),
            Arc::new(crate::billing::catalog::PricingCatalog::new()),
        ),
        &format!("/gemini/cc/v1beta/models/gemini-test:generateContent?key={DOWNSTREAM_KEY}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.len() > 16 * 1024 * 1024);
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let part = &value["candidates"][0]["content"]["parts"][0];
    assert!(part["inlineData"]["data"].as_str().unwrap() == image_data);
    let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
    assert!(!usage.stream);
    assert_eq!(usage.output_tokens, 1448);
    postgres.soft_delete_account(pool.id).await.unwrap();
    postgres.drop_test_schema().await.unwrap();
}

fn stream_values(body: &Bytes, alt: &str) -> Vec<serde_json::Value> {
    if alt.is_empty() {
        serde_json::from_slice(body).unwrap()
    } else {
        sse_values(body)
    }
}

fn expected_public_stream_error(request_id: &str) -> serde_json::Value {
    serde_json::json!({"error":{
        "code":503,
        "message":format!("The model service did not respond in time. Please try again. (error id: {request_id})"),
        "status":"UNAVAILABLE"
    }})
}

async fn send_stream_with_body_deadline(app: Router, path: &str) -> (StatusCode, HeaderMap, Bytes) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(REQUEST_BODY))
        .unwrap();
    let response = timeout(Duration::from_secs(6), app.oneshot(request))
        .await
        .expect("router headers deadline")
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = timeout(
        Duration::from_secs(1),
        axum::body::to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .expect("body must close before the configured two-second idle timeout")
    .unwrap();
    (status, headers, body)
}

async fn assert_released_stream(manager: &DispatchManager, pool_id: u64, upstream: &MockUpstream) {
    let drain = manager.drain_release_intents(Duration::from_secs(1)).await;
    assert!(drain.drained, "stream lease release must drain immediately");
    let snapshot = manager
        .load_pool_runtime_snapshots(Platform::Gemini, &[pool_id], &[])
        .await
        .unwrap()
        .pop()
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.in_flight, 0);
    assert_eq!(snapshot.global_in_flight, 0);
    timeout(Duration::from_secs(1), async {
        while upstream
            .dropped_bodies
            .load(std::sync::atomic::Ordering::SeqCst)
            == 0
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("upstream body must be dropped without waiting for its thirty-second tail");
}

#[tokio::test]
async fn gemini_router_error_ends_sse_and_array_before_same_chunk_later_chunk_or_idle_tail() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for alt in ["", "&alt=sse"] {
        for mode in ["same-chunk", "next-chunk", "idle"] {
            let error =
                serde_json::json!({"error":{"code":403,"message":"private upstream failure"}});
            let secret = success("PRIVATE_AFTER_ERROR");
            let mut reply = Reply::sse(vec![(Duration::ZERO, text_delta("visible"))]);
            if mode == "same-chunk" {
                reply.chunks.push((
                    Duration::from_millis(40),
                    Bytes::from(format!("data: {error}\n\ndata: {secret}\n\n")),
                ));
            } else {
                reply.chunks.push((
                    Duration::from_millis(40),
                    Bytes::from(format!("data: {error}\n\n")),
                ));
                if mode == "next-chunk" {
                    reply.chunks.push((
                        Duration::from_millis(40),
                        Bytes::from(format!("data: {secret}\n\n")),
                    ));
                }
            }
            reply.chunks.push((
                Duration::from_secs(30),
                Bytes::from_static(b": delayed tail\n\n"),
            ));
            let upstream = MockUpstream::start(reply).await;
            let pool = create_gemini_pool(
                &postgres,
                &format!("g4-p1-error-{mode}-{alt}"),
                &upstream,
                1,
                AccountAuthType::XGoogApiKey,
                "up-key",
            )
            .await;
            manager.invalidate_static_pool_snapshot();
            let recorder = Arc::new(UsageRecorder::new(16));
            let path = format!(
                "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}{alt}"
            );
            let (status, headers, body) = send_stream_with_body_deadline(
                router(
                    manager.clone(),
                    recorder.clone(),
                    Arc::new(crate::billing::catalog::PricingCatalog::new()),
                ),
                &path,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let request_id = headers["request-id"].to_str().unwrap();
            let values = stream_values(&body, alt);
            assert_eq!(
                values,
                vec![
                    serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"visible"}]}}],"modelVersion":"gemini-test"}),
                    expected_public_stream_error(request_id),
                ],
                "{mode} {alt}"
            );
            assert!(!String::from_utf8_lossy(&body).contains("PRIVATE_AFTER_ERROR"));
            assert!(!String::from_utf8_lossy(&body).contains("private upstream"));
            if alt.is_empty() {
                assert_eq!(body.last(), Some(&b']'));
            }
            let usage = wait_for_usage_record(&recorder, request_id).await;
            assert_eq!(usage.status, UsageRecordStatus::StreamError);
            assert_eq!(usage.public_error_status_code, Some(503));
            assert_eq!(usage.external_attempts.len(), 1);
            assert_eq!(
                recorder
                    .query(UsageRecordQuery {
                        request_id: Some(request_id.into()),
                        ..Default::default()
                    })
                    .records
                    .len(),
                1
            );
            assert_eq!(upstream.requests().len(), 1);
            assert_released_stream(&manager, pool.id, &upstream).await;
            postgres.soft_delete_account(pool.id).await.unwrap();
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_eof_without_terminal_is_stream_error_for_both_framings_even_with_usage() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for alt in ["", "&alt=sse"] {
        for with_usage in [false, true] {
            let mut parts = vec![(Duration::ZERO, text_delta("partial"))];
            if with_usage {
                parts.push((Duration::from_millis(20), serde_json::json!({"usageMetadata":{"promptTokenCount":900,"candidatesTokenCount":800}})));
            }
            let upstream = MockUpstream::start(Reply::sse(parts)).await;
            let pool = create_gemini_pool(
                &postgres,
                &format!("g4-p1-eof-{with_usage}-{alt}"),
                &upstream,
                1,
                AccountAuthType::XGoogApiKey,
                "up-key",
            )
            .await;
            manager.invalidate_static_pool_snapshot();
            let recorder = Arc::new(UsageRecorder::new(16));
            let path = format!(
                "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}{alt}"
            );
            let (status, headers, body) = send_stream_with_body_deadline(
                router(
                    manager.clone(),
                    recorder.clone(),
                    Arc::new(crate::billing::catalog::PricingCatalog::new()),
                ),
                &path,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let request_id = headers["request-id"].to_str().unwrap();
            let mut expected = vec![
                serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"partial"}]}}],"modelVersion":"gemini-test"}),
            ];
            if with_usage {
                expected.push(serde_json::json!({"usageMetadata":{"promptTokenCount":900,"candidatesTokenCount":800},"modelVersion":"gemini-test"}));
            }
            expected.push(expected_public_stream_error(request_id));
            assert_eq!(stream_values(&body, alt), expected);
            let usage = wait_for_usage_record(&recorder, request_id).await;
            assert_eq!(usage.status, UsageRecordStatus::StreamError);
            assert_eq!(usage.public_error_status_code, Some(503));
            assert_eq!(usage.external_attempts.len(), 1);
            assert_released_stream(&manager, pool.id, &upstream).await;
            postgres.soft_delete_account(pool.id).await.unwrap();
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn gemini_router_terminal_without_usage_is_success_and_later_usage_still_commits() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    for alt in ["", "&alt=sse"] {
        for late_usage in [false, true] {
            let mut parts = vec![(
                Duration::ZERO,
                serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"complete"}]},"finishReason":"STOP"}],"modelVersion":"upstream-test"}),
            )];
            if late_usage {
                parts.push((Duration::from_millis(40), serde_json::json!({"usageMetadata":{"promptTokenCount":20,"cachedContentTokenCount":4,"candidatesTokenCount":3,"totalTokenCount":23}})));
            }
            let upstream = MockUpstream::start(Reply::sse(parts)).await;
            let pool = create_gemini_pool(
                &postgres,
                &format!("g4-p1-terminal-{late_usage}-{alt}"),
                &upstream,
                1,
                AccountAuthType::XGoogApiKey,
                "up-key",
            )
            .await;
            manager.invalidate_static_pool_snapshot();
            let recorder = Arc::new(UsageRecorder::new(16));
            let path = format!(
                "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent?key={DOWNSTREAM_KEY}{alt}"
            );
            let (status, headers, body) = send_stream_with_body_deadline(
                router(
                    manager.clone(),
                    recorder.clone(),
                    Arc::new(crate::billing::catalog::PricingCatalog::new()),
                ),
                &path,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let mut expected = vec![
                serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"complete"}]},"finishReason":"STOP"}],"modelVersion":"gemini-test"}),
            ];
            if late_usage {
                expected.push(serde_json::json!({"usageMetadata":{"promptTokenCount":20,"cachedContentTokenCount":4,"candidatesTokenCount":3,"totalTokenCount":23},"modelVersion":"gemini-test"}));
            }
            assert_eq!(stream_values(&body, alt), expected);
            let usage =
                wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
            assert_eq!(usage.status, UsageRecordStatus::Success);
            assert_eq!(usage.public_error_status_code, None);
            assert_eq!(usage.external_attempts.len(), 1);
            if late_usage {
                assert_eq!(usage.billable_input_tokens, 16);
                assert_eq!(usage.cache_read_input_tokens, 4);
                assert_eq!(usage.cache_creation_input_tokens, 0);
                assert_eq!(usage.output_tokens, 3);
            }
            assert_released_stream(&manager, pool.id, &upstream).await;
            postgres.soft_delete_account(pool.id).await.unwrap();
        }
    }
    postgres.drop_test_schema().await.unwrap();
}
