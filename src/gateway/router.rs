//! Anthropic API 路由配置

use std::sync::Arc;

use axum::{
    Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post},
};

use crate::common::auth::RequestApiKeyStore;
use crate::config::runtime::RuntimeConfigStore;
use crate::dispatch::DispatchManager;

use crate::billing::catalog::PricingCatalog;
use crate::models::catalog::ModelCapabilitiesCatalog;
use crate::shaping::creation_control::PromptCacheCreationController;
use crate::shaping::tracker::PromptCacheTracker;
use crate::usage::UsageRecorder;

use super::{
    admission::{
        RequestAdmissionController, RequestAdmissionMiddlewareState, request_admission_middleware,
    },
    auth::{auth_middleware, cors_layer},
    body::MAX_MESSAGES_BODY_SIZE,
    entry::post_messages,
    envelope,
    ingress_capture::capture_http_ingress,
    local_endpoints::{count_tokens, get_model, get_models},
    state::AppState,
};

pub struct AnthropicRouterDependencies {
    pub runtime: Arc<RuntimeConfigStore>,
    pub request_api_keys: Arc<RequestApiKeyStore>,
    pub request_admission: Arc<RequestAdmissionController>,
    pub usage_recorder: Arc<UsageRecorder>,
    pub prompt_cache: Arc<PromptCacheTracker>,
    pub prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pub pricing_catalog: Arc<PricingCatalog>,
    pub model_capabilities: Arc<ModelCapabilitiesCatalog>,
    pub account_manager: Option<Arc<DispatchManager>>,
}

/// 创建网关路由。地址一律以平台开头：`/claude[/{name}]/v1/...`、`/gemini[/{name}]/v1beta/...`。
///
/// # Claude 端点（`P` 为 `/claude`、`/claude/cc`、`/claude/ha`、`/claude/na` 或 `/claude/{name}`）
/// - `GET P/v1/models` - 获取可用模型列表
/// - `POST P/v1/messages` - 创建消息（对话）
/// - `POST P/v1/messages/count_tokens` - 计算 token 数量
/// - `GET P/api/hello` - Claude Code 预连接探测
///
/// Gemini 端点由 `protocol_router` 按 `/gemini` 命名空间分发。
///
/// # 认证
/// 所有 `/v1` 路径需要 API Key 认证，支持：
/// - `x-api-key` header
/// - `Authorization: Bearer <token>` header
///
pub fn create_router(dependencies: AnthropicRouterDependencies) -> Router {
    let AnthropicRouterDependencies {
        runtime,
        request_api_keys,
        request_admission,
        usage_recorder,
        prompt_cache,
        prompt_cache_creation_controller,
        pricing_catalog,
        model_capabilities,
        account_manager,
    } = dependencies;
    let mut base_state = AppState::new(
        request_api_keys,
        usage_recorder.clone(),
        prompt_cache,
        prompt_cache_creation_controller,
    )
    .with_runtime(runtime)
    .with_pricing_catalog(pricing_catalog)
    .with_model_capabilities(model_capabilities);

    if let Some(manager) = account_manager {
        base_state = base_state.with_account_manager(manager);
    }

    let protocol_state = base_state.clone();
    let (v1_state, na_v1_state, cc_v1_state, ha_v1_state) = route_prompt_cache_states(base_state);
    let mut router = Router::new();
    for adapter in [crate::platform::adapter(crate::platform::Platform::Claude)] {
        let request_admission_state = RequestAdmissionMiddlewareState::new(
            request_admission.clone(),
            usage_recorder.clone(),
            adapter.platform(),
        );
        // 这个平台的路由都在它的命名空间下：默认路由就是命名空间本身，其余是 `{namespace}/{name}`。
        let namespace = crate::config::routes::platform_route_namespace(adapter.platform());
        for (prefix, state) in [
            (namespace.clone(), v1_state.clone()),
            (format!("{namespace}/na"), na_v1_state.clone()),
            (format!("{namespace}/cc"), cc_v1_state.clone()),
            (format!("{namespace}/ha"), ha_v1_state.clone()),
        ] {
            let state = state.with_adapter(adapter);
            let mut protected = Router::new();
            for ingress in adapter.ingress().ingress_routes() {
                if ingress.action == crate::platform::ingress::IngressAction::Hello {
                    router = router.route(
                        &format!("{prefix}{}", ingress.path),
                        get(api_hello).with_state(state.clone()),
                    );
                    continue;
                }
                let path = ingress.path.strip_prefix("/v1").unwrap_or(ingress.path);
                protected =
                    register_endpoint(protected, path, ingress.action, &request_admission_state);
            }
            let protected = protected
                .method_not_allowed_fallback(method_not_allowed)
                .layer(middleware::from_fn_with_state(
                    state.clone(),
                    super::route_context::route_middleware,
                ))
                .layer(middleware::from_fn_with_state(
                    state.clone(),
                    auth_middleware,
                ))
                .with_state(state);
            router = router.nest(&format!("{prefix}/v1"), protected);
        }
        let custom_state = v1_state.clone().with_adapter(adapter);
        let mut custom = Router::new();
        for ingress in adapter.ingress().ingress_routes() {
            if ingress.action == crate::platform::ingress::IngressAction::Hello {
                router = router.route(
                    &format!("{namespace}/{{route}}{}", ingress.path),
                    get(api_hello).with_state(custom_state.clone()),
                );
                continue;
            }
            custom = register_endpoint(
                custom,
                &format!("/{{route}}{}", ingress.path),
                ingress.action,
                &request_admission_state,
            );
        }
        let custom = custom
            .method_not_allowed_fallback(method_not_allowed)
            .layer(middleware::from_fn_with_state(
                custom_state.clone(),
                super::route_context::route_middleware,
            ))
            .layer(middleware::from_fn_with_state(
                custom_state.clone(),
                auth_middleware,
            ))
            .with_state(custom_state);
        router = router.nest(&namespace, custom);
    }
    let claude = router.fallback(route_not_found);
    super::protocol_router::compose_with_admission(claude, protocol_state, request_admission)
        .layer(middleware::map_response(mark_non_retryable_client_errors))
        .layer(cors_layer())
        .layer(DefaultBodyLimit::max(MAX_MESSAGES_BODY_SIZE))
        .layer(middleware::from_fn(capture_http_ingress))
}

fn register_endpoint(
    router: Router<AppState>,
    path: &str,
    action: crate::platform::ingress::IngressAction,
    admission: &RequestAdmissionMiddlewareState,
) -> Router<AppState> {
    use crate::platform::ingress::IngressAction;
    match action {
        IngressAction::Generate => router.route(
            path,
            post(post_messages).layer(middleware::from_fn_with_state(
                admission.clone(),
                request_admission_middleware,
            )),
        ),
        IngressAction::CountTokens => router.route(path, post(count_tokens)),
        IngressAction::ListModels => router.route(path, get(get_models)),
        IngressAction::GetModel => router.route(path, get(get_model)),
        IngressAction::Hello => router,
    }
}

/// `GET` routes also answer `HEAD` in axum; the empty 200 carries a request id like other replies.
async fn api_hello(State(state): State<AppState>) -> Response {
    state.adapter.ingress().hello(&envelope::request_id())
}

async fn route_not_found() -> Response {
    envelope::error_response(StatusCode::NOT_FOUND, "not_found_error", "Not Found")
}

async fn method_not_allowed() -> Response {
    envelope::error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        "invalid_request_error",
        "Method Not Allowed",
    )
}

/// Covers client errors built outside the envelope helpers (framework rejections, handler
/// shortcuts) so every non-retryable 4xx tells Claude Code not to retry.
async fn mark_non_retryable_client_errors(mut response: Response) -> Response {
    let status = response.status();
    envelope::insert_should_retry_header(response.headers_mut(), status);
    response
}

fn route_prompt_cache_states(base_state: AppState) -> (AppState, AppState, AppState, AppState) {
    (
        base_state.clone(),
        base_state.clone(),
        base_state.clone(),
        base_state,
    )
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, Bytes},
        http::Request,
    };
    use tower::ServiceExt;

    use crate::config::{Config, RequestAdmissionConfig};

    use super::*;

    fn base_state() -> AppState {
        AppState::new(
            Arc::new(RequestApiKeyStore::new(["test-key"])),
            Arc::new(UsageRecorder::new(10)),
            Arc::new(PromptCacheTracker::default()),
            Arc::new(PromptCacheCreationController::default()),
        )
    }

    #[test]
    fn route_prompt_cache_states_share_prompt_cache() {
        let (v1_state, na_v1_state, cc_v1_state, ha_v1_state) =
            route_prompt_cache_states(base_state());

        assert!(Arc::ptr_eq(
            &v1_state.prompt_cache,
            &na_v1_state.prompt_cache
        ));
        assert!(Arc::ptr_eq(
            &v1_state.prompt_cache,
            &cc_v1_state.prompt_cache
        ));
        assert!(Arc::ptr_eq(
            &v1_state.prompt_cache,
            &ha_v1_state.prompt_cache
        ));
    }

    #[tokio::test]
    async fn authentication_is_outer_to_message_admission_for_five_rounds() {
        let state = base_state();
        let controller = Arc::new(RequestAdmissionController::new(RequestAdmissionConfig {
            rpm: 0,
            max_concurrent_requests: 1,
            max_queued_requests: 0,
            queue_timeout_ms: 0,
        }));
        let admission_state = RequestAdmissionMiddlewareState::new(
            controller,
            state.usage_recorder.clone(),
            state.adapter.platform(),
        );
        let app = Router::new()
            .route(
                "/messages",
                post(|| async { "ok" }).layer(middleware::from_fn_with_state(
                    admission_state,
                    request_admission_middleware,
                )),
            )
            .layer(middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .with_state(state);

        for _ in 0..5 {
            let request = Request::builder()
                .method("POST")
                .uri("/messages")
                .header("x-api-key", "test-key")
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
        }

        let unauthorized = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/messages")
                    .header("x-api-key", "wrong-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn actual_anthropic_message_routes_reject_before_handler_for_five_rounds() {
        const PATHS: [&str; 5] = [
            "/claude/v1/messages",
            "/claude/na/v1/messages",
            "/claude/cc/v1/messages",
            "/claude/ha/v1/messages",
            "/claude/demo/v1/messages",
        ];
        let body = serde_json::json!({
            "model": "claude-sonnet-4-20250514",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "ping"}]
        })
        .to_string();

        for round in 0..5 {
            let keys = PATHS
                .iter()
                .enumerate()
                .map(|(index, _)| format!("actual-route-{round}-{index}"))
                .collect::<Vec<_>>();
            let mut config = Config::default();
            config.routes.route_mut("/claude/demo").cache_policy =
                crate::config::CacheRoutePolicyPatch {
                    cache_type: Some(crate::config::PromptCacheStrategyType::CurrentHighCache),
                    route_namespace: Some(true),
                    ..Default::default()
                };
            let app = create_router(AnthropicRouterDependencies {
                runtime: RuntimeConfigStore::new(config, None),
                request_api_keys: Arc::new(RequestApiKeyStore::new(&keys)),
                request_admission: Arc::new(RequestAdmissionController::new(
                    RequestAdmissionConfig {
                        rpm: 1,
                        max_concurrent_requests: 0,
                        max_queued_requests: 0,
                        queue_timeout_ms: 0,
                    },
                )),

                usage_recorder: Arc::new(UsageRecorder::new(10)),
                prompt_cache: Arc::new(PromptCacheTracker::default()),
                prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
                pricing_catalog: Arc::new(PricingCatalog::new()),
                model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
                account_manager: None,
            });

            for (path, key) in PATHS.iter().zip(&keys) {
                let make_request = || {
                    Request::builder()
                        .method("POST")
                        .uri(*path)
                        .header("content-type", "application/json")
                        .header("x-api-key", key)
                        .body(Body::from(body.clone()))
                        .unwrap()
                };
                let first = app.clone().oneshot(make_request()).await.unwrap();
                assert_ne!(first.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
                axum::body::to_bytes(first.into_body(), 64 * 1024)
                    .await
                    .unwrap();

                let rejected = app.clone().oneshot(make_request()).await.unwrap();
                assert_eq!(rejected.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
                assert!(
                    !rejected.headers().contains_key("x-should-retry"),
                    "rate limits must stay retryable"
                );
            }
        }
    }

    #[tokio::test]
    async fn all_message_routes_normalize_oversized_bodies_without_a_provider_for_five_rounds() {
        const PATHS: [&str; 5] = [
            "/claude/v1/messages",
            "/claude/na/v1/messages",
            "/claude/cc/v1/messages",
            "/claude/ha/v1/messages",
            "/claude/demo/v1/messages",
        ];
        let mut config = Config::default();
        config.routes.route_mut("/claude/demo").cache_policy =
            crate::config::CacheRoutePolicyPatch {
                cache_type: Some(crate::config::PromptCacheStrategyType::CurrentHighCache),
                route_namespace: Some(true),
                ..Default::default()
            };
        let app = create_router(AnthropicRouterDependencies {
            runtime: RuntimeConfigStore::new(config, None),
            request_api_keys: Arc::new(RequestApiKeyStore::new(["body-limit-key"])),
            request_admission: Arc::new(RequestAdmissionController::new(
                RequestAdmissionConfig::disabled(),
            )),

            usage_recorder: Arc::new(UsageRecorder::new(10)),
            prompt_cache: Arc::new(PromptCacheTracker::default()),
            prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
            pricing_catalog: Arc::new(PricingCatalog::new()),
            model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
            account_manager: None,
        });
        let oversized = Bytes::from(vec![b'x'; MAX_MESSAGES_BODY_SIZE + 1]);

        for _round in 0..5 {
            for path in PATHS {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(path)
                            .header("content-type", "application/json")
                            .header("x-api-key", "body-limit-key")
                            .body(Body::from(oversized.clone()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
                assert_eq!(response.headers()["x-should-retry"], "false");
                let request_id = response
                    .headers()
                    .get("request-id")
                    .and_then(|value| value.to_str().ok())
                    .expect("oversized response must carry request-id")
                    .to_string();
                assert_eq!(
                    response
                        .headers()
                        .get("anthropic-request-id")
                        .and_then(|value| value.to_str().ok()),
                    Some(request_id.as_str())
                );
                let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                    .await
                    .unwrap();
                let value: serde_json::Value = serde_json::from_slice(&body)
                    .expect("oversized response must use the Anthropic JSON envelope");
                assert_eq!(value["type"], "error");
                assert_eq!(value["error"]["type"], "request_too_large");
                assert_eq!(value["request_id"], request_id);
            }
        }
    }

    fn test_router(keys: &[&str]) -> Router {
        let mut config = Config::default();
        config.routes.route_mut("/claude/demo").cache_policy =
            crate::config::CacheRoutePolicyPatch {
                cache_type: Some(crate::config::PromptCacheStrategyType::CurrentHighCache),
                route_namespace: Some(true),
                ..Default::default()
            };
        test_router_with_runtime(keys, RuntimeConfigStore::new(config, None))
    }

    fn test_router_with_runtime(keys: &[&str], runtime: Arc<RuntimeConfigStore>) -> Router {
        create_router(AnthropicRouterDependencies {
            runtime,
            request_api_keys: Arc::new(RequestApiKeyStore::new(keys)),
            request_admission: Arc::new(RequestAdmissionController::new(
                RequestAdmissionConfig::disabled(),
            )),

            usage_recorder: Arc::new(UsageRecorder::new(10)),
            prompt_cache: Arc::new(PromptCacheTracker::default()),
            prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
            pricing_catalog: Arc::new(PricingCatalog::new()),
            model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
            account_manager: None,
        })
    }

    /// R0 路由行为快照：5 个前缀 × messages / count_tokens / models / models/{id}，
    /// 记录状态码与入口拒绝记录里的 endpoint（docs/platform-refactor/06-优化清单.md O4）。
    #[tokio::test]
    async fn refactor_snapshot_route_behavior() {
        let usage_recorder = Arc::new(UsageRecorder::new(100));
        let mut config = Config::default();
        config.routes.route_mut("/claude/demo").cache_policy =
            crate::config::CacheRoutePolicyPatch {
                cache_type: Some(crate::config::PromptCacheStrategyType::CurrentHighCache),
                route_namespace: Some(true),
                ..Default::default()
            };
        let app = create_router(AnthropicRouterDependencies {
            runtime: RuntimeConfigStore::new(config, None),
            request_api_keys: Arc::new(RequestApiKeyStore::new(["snapshot-key"])),
            request_admission: Arc::new(RequestAdmissionController::new(
                RequestAdmissionConfig::disabled(),
            )),
            usage_recorder: usage_recorder.clone(),
            prompt_cache: Arc::new(PromptCacheTracker::default()),
            prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
            pricing_catalog: Arc::new(PricingCatalog::new()),
            model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
            account_manager: None,
        });
        let body = r#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"ping"}]}"#;
        let mut rows = Vec::new();
        for prefix in [
            "/claude",
            "/claude/cc",
            "/claude/ha",
            "/claude/na",
            "/claude/demo",
            "/claude/missing",
        ] {
            for (method, path) in [
                ("POST", "/v1/messages"),
                ("POST", "/v1/messages/count_tokens"),
                ("GET", "/v1/models"),
                ("GET", "/v1/models/claude-sonnet-4-6"),
                ("GET", "/api/hello"),
            ] {
                let uri = format!("{prefix}{path}");
                let mut builder = Request::builder()
                    .method(method)
                    .uri(&uri)
                    .header("x-api-key", "snapshot-key");
                let request_body = if method == "POST" {
                    builder = builder.header("content-type", "application/json");
                    Body::from(body)
                } else {
                    Body::empty()
                };
                let response = app
                    .clone()
                    .oneshot(builder.body(request_body).unwrap())
                    .await
                    .unwrap();
                let status = response.status().as_u16();
                let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let value: serde_json::Value =
                    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
                rows.push(serde_json::json!({
                    "method": method,
                    "uri": uri,
                    "status": status,
                    "errorType": value.pointer("/error/type"),
                    "inputTokens": value.get("input_tokens"),
                    "modelsCount": value.get("data").and_then(|data| data.as_array()).map(Vec::len),
                }));
            }
        }
        let mut endpoints = usage_recorder
            .records_snapshot()
            .into_iter()
            .map(|record| record.endpoint)
            .collect::<Vec<_>>();
        endpoints.sort();
        crate::refactor_snapshots::assert_snapshot(
            "route_behavior.json",
            &serde_json::json!({ "responses": rows, "recordedEndpoints": endpoints }),
        );
    }

    async fn message_status(app: &Router, endpoint: &str) -> StatusCode {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(endpoint)
                    .header("content-type", "application/json")
                    .header("x-api-key", "runtime-update-key")
                    .body(Body::from(
                        r#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"ping"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        status
    }

    #[tokio::test]
    async fn admin_route_update_is_visible_to_request_path() {
        let runtime = RuntimeConfigStore::new(Config::default(), None);
        let app = test_router_with_runtime(&["runtime-update-key"], runtime.clone());
        assert_eq!(
            message_status(&app, "/claude/cc/v1/messages")
                .await
                .as_u16(),
            529
        );

        runtime
            .update(|config| config.routes.route_mut("/claude/cc").enabled = false)
            .unwrap();
        assert_eq!(
            message_status(&app, "/claude/cc/v1/messages").await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            message_status(&app, "/claude/na/v1/messages")
                .await
                .as_u16(),
            529
        );

        runtime
            .update(|config| config.routes.route_mut("/claude/cc").enabled = true)
            .unwrap();
        assert_eq!(
            message_status(&app, "/claude/cc/v1/messages")
                .await
                .as_u16(),
            529
        );
    }

    #[tokio::test]
    async fn admin_route_update_is_visible_to_request_path_allowed_routes() {
        let mut config = Config::default();
        config.set_request_api_key_policies([crate::config::RequestApiKeyPolicy {
            api_key: "runtime-update-key".into(),
            name: "runtime update".into(),
            enabled: true,
            request_admission: None,
            usage_limits: vec![],
            allowed_routes: vec![],
        }]);
        let runtime = RuntimeConfigStore::new(config, None);
        let app = test_router_with_runtime(&["runtime-update-key"], runtime.clone());
        assert_eq!(
            message_status(&app, "/claude/cc/v1/messages")
                .await
                .as_u16(),
            529
        );

        runtime
            .update(|config| {
                config.request_api_key_policies[0].allowed_routes = vec!["/claude/na".into()];
            })
            .unwrap();
        assert_eq!(
            message_status(&app, "/claude/cc/v1/messages").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            message_status(&app, "/claude/na/v1/messages")
                .await
                .as_u16(),
            529
        );

        runtime
            .update(|config| config.request_api_key_policies[0].allowed_routes.clear())
            .unwrap();
        assert_eq!(
            message_status(&app, "/claude/cc/v1/messages")
                .await
                .as_u16(),
            529
        );
    }

    #[tokio::test]
    async fn authentication_failures_tell_clients_not_to_retry_for_five_rounds() {
        const PATHS: [&str; 5] = [
            "/claude/v1/messages",
            "/claude/na/v1/messages",
            "/claude/cc/v1/messages",
            "/claude/ha/v1/messages",
            "/claude/demo/v1/messages",
        ];
        let app = test_router(&["should-retry-key"]);
        for _round in 0..5 {
            for path in PATHS {
                for key in [Some("wrong-key"), None] {
                    let mut request = Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("content-type", "application/json");
                    if let Some(key) = key {
                        request = request.header("x-api-key", key);
                    }
                    let response = app
                        .clone()
                        .oneshot(request.body(Body::from("{}")).unwrap())
                        .await
                        .unwrap();
                    assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
                    assert_eq!(response.headers()["x-should-retry"], "false", "{path}");
                    let request_id = response.headers()["request-id"]
                        .to_str()
                        .unwrap()
                        .to_string();
                    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(value["error"]["type"], "authentication_error");
                    assert_eq!(value["request_id"], request_id);
                }
            }
        }
    }

    async fn json_error_body(response: Response) -> serde_json::Value {
        let request_id = response
            .headers()
            .get("request-id")
            .and_then(|value| value.to_str().ok())
            .expect("error response must carry request-id")
            .to_string();
        assert_eq!(response.headers()["x-should-retry"], "false");
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&body).expect("error must use the Anthropic JSON envelope");
        assert_eq!(value["type"], "error");
        assert_eq!(value["request_id"], request_id);
        value
    }

    #[tokio::test]
    async fn claude_code_preconnect_probe_is_reachable_without_auth_for_five_rounds() {
        let app = test_router(&["hello-key"]);
        for _round in 0..5 {
            for path in [
                "/claude/api/hello",
                "/claude/na/api/hello",
                "/claude/cc/api/hello",
                "/claude/ha/api/hello",
                "/claude/demo/api/hello",
            ] {
                for method in ["HEAD", "GET"] {
                    let response = app
                        .clone()
                        .oneshot(
                            Request::builder()
                                .method(method)
                                .uri(path)
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(
                        response.status(),
                        axum::http::StatusCode::OK,
                        "{method} {path}"
                    );
                    assert!(response.headers().contains_key("request-id"));
                }
            }
        }
    }

    #[tokio::test]
    async fn unmatched_routes_and_methods_return_anthropic_error_envelopes_for_five_rounds() {
        let app = test_router(&["fallback-key"]);
        for _round in 0..5 {
            for (method, path) in [
                ("GET", "/claude"),
                ("GET", "/claude/cc"),
                ("HEAD", "/claude/cc"),
                ("GET", "/claude/v1/nope"),
                ("GET", "/claude/v1/models/claude-sonnet-4-6/extra"),
                ("POST", "/claude/demo/v1/unknown"),
                // 不带平台的地址不属于任何路由。
                ("POST", "/v1/messages"),
                ("POST", "/v1/messages/count_tokens"),
                ("GET", "/v1/models"),
                ("POST", "/cc/v1/messages"),
                ("POST", "/ha/v1/messages"),
                ("POST", "/na/v1/messages"),
                ("POST", "/dfcache/demo/v1/messages"),
                ("GET", "/api/hello"),
                ("GET", "/cc/api/hello"),
                ("POST", "/claudex/v1/messages"),
            ] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(path)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    axum::http::StatusCode::NOT_FOUND,
                    "{method} {path}"
                );
                if method == "HEAD" {
                    continue;
                }
                let value = json_error_body(response).await;
                assert_eq!(value["error"]["type"], "not_found_error", "{path}");
            }

            for path in [
                "/claude/v1/messages",
                "/claude/cc/v1/messages",
                "/claude/cc/v1/models",
            ] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("DELETE")
                            .uri(path)
                            .header("x-api-key", "fallback-key")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    axum::http::StatusCode::METHOD_NOT_ALLOWED,
                    "{path}"
                );
                let value = json_error_body(response).await;
                assert_eq!(value["error"]["type"], "invalid_request_error", "{path}");

                let unauthenticated = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("DELETE")
                            .uri(path)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    unauthenticated.status(),
                    axum::http::StatusCode::UNAUTHORIZED,
                    "{path}: method probing still requires a key"
                );
            }
        }
    }

    /// 保留名（v1、v1beta、api）不是路由名：把它们放在路由名的位置上，或者用没有配的路由名，都是 404，
    /// 不会被当成默认路由 /claude 的请求。
    #[tokio::test]
    async fn reserved_names_and_unconfigured_route_names_are_not_routes() {
        let app = test_router(&["runtime-update-key"]);
        for endpoint in [
            "/claude/v1/v1/messages",
            "/claude/v1beta/v1/messages",
            "/claude/api/v1/messages",
            "/claude/missing/v1/messages",
            "/claude/demo-other/v1/messages",
            "/claude/cc/demo/v1/messages",
        ] {
            assert_eq!(
                message_status(&app, endpoint).await,
                StatusCode::NOT_FOUND,
                "{endpoint}"
            );
        }
        // 对照：配了的路由能进到调度（没有账号，529）。
        for endpoint in [
            "/claude/v1/messages",
            "/claude/cc/v1/messages",
            "/claude/demo/v1/messages",
        ] {
            assert_eq!(
                message_status(&app, endpoint).await.as_u16(),
                529,
                "{endpoint}"
            );
        }
    }

    fn multipart_file_body(boundary: &str, file_bytes: usize) -> Bytes {
        let prefix = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        );
        let suffix = format!("\r\n--{boundary}--\r\n");
        let mut body = Vec::with_capacity(prefix.len() + file_bytes + suffix.len());
        body.extend_from_slice(prefix.as_bytes());
        body.resize(body.len() + file_bytes, b'x');
        body.extend_from_slice(suffix.as_bytes());
        Bytes::from(body)
    }
}
