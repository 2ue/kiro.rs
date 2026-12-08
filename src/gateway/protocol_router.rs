use axum::{
    Router,
    extract::{OriginalUri, Request, State},
    http::StatusCode,
    response::Response,
};
use tower::ServiceExt;

use crate::common::contracts::{errors::PublicError, platform::Platform};

use super::{envelope, state::AppState};

#[derive(Clone)]
struct ProtocolRouters {
    claude: Router,
    gemini: Option<Router>,
    state: AppState,
}

#[cfg(test)]
pub(super) fn compose(claude: Router, state: AppState) -> Router {
    compose_with_admission(
        claude,
        state,
        std::sync::Arc::new(super::admission::RequestAdmissionController::new(
            crate::config::RequestAdmissionConfig::default(),
        )),
    )
}
pub(super) fn compose_with_admission(
    claude: Router,
    state: AppState,
    controller: std::sync::Arc<super::admission::RequestAdmissionController>,
) -> Router {
    let gemini = platform_router(state.clone(), controller);
    Router::new()
        .fallback(dispatch)
        .with_state(ProtocolRouters {
            claude,
            gemini,
            state,
        })
}

async fn dispatch(State(routers): State<ProtocolRouters>, request: Request) -> Response {
    let uri = request
        .extensions()
        .get::<OriginalUri>()
        .map(|value| &value.0)
        .unwrap_or_else(|| request.uri());
    let config = routers.state.runtime.snapshot();
    // 地址 → 平台：地址以平台开头，共用路径（模型列表 / 模型详情）归哪个协议就由它决定。平台命名空间下
    // 没有配的路由名也归该平台（404 用它的格式）；不在任何命名空间里的地址没有平台。
    let route_platform = crate::config::routes::platform_for_route_prefix(uri.path());
    let ingress = crate::platform::downstream_protocol(Platform::Gemini).unwrap();
    if !ingress.owns_request(request.method(), uri, route_platform) {
        return routers.claude.oneshot(request).await.unwrap();
    }
    if !config
        .compiled_routes
        .as_ref()
        .is_some_and(|routes| routes.endpoint_enabled_for_platform(Platform::Gemini, uri.path()))
    {
        return public_error(StatusCode::NOT_FOUND, "Not Found");
    }
    let endpoint = match ingress.resolve_endpoint(request.method(), uri) {
        Ok(endpoint) => endpoint,
        Err(error) => return public_error(error.status, &error.message),
    };
    let identity = ingress
        .extract_key(request.headers(), uri)
        .and_then(|key| routers.state.request_api_keys.authenticate(&key));
    let Some(identity) = identity else {
        return public_error(StatusCode::UNAUTHORIZED, "Invalid API key");
    };
    if config
        .request_api_key_policies()
        .iter()
        .find(|policy| {
            crate::common::auth::request_api_key_id(&policy.api_key) == identity.stable_id()
        })
        .filter(|policy| !policy.allowed_routes.is_empty())
        .is_some_and(|policy| {
            !policy.allowed_routes.iter().any(|rule| {
                crate::config::routes::normalize_route_prefix(rule) == endpoint.route_prefix
            })
        })
    {
        return public_error(
            StatusCode::FORBIDDEN,
            "API key is not allowed to access this route",
        );
    }
    dispatch_ready(routers, request, endpoint, identity).await
}

pub(super) fn public_error(status: StatusCode, message: &str) -> Response {
    let renderer = crate::platform::downstream_protocol(Platform::Gemini)
        .unwrap()
        .error_renderer();
    let request_id = envelope::request_id();
    let error = renderer.prepare_public_error(
        PublicError {
            status,
            error_type: String::new(),
            message: message.to_string(),
            headers: Vec::new(),
        },
        &request_id,
        &request_id,
    );
    renderer.render(&error, &request_id)
}

fn platform_router(
    state: AppState,
    controller: std::sync::Arc<super::admission::RequestAdmissionController>,
) -> Option<Router> {
    use axum::{
        middleware,
        routing::{get, post},
    };
    let adapter = crate::platform::registered_adapter(Platform::Gemini)?;
    let state = state.with_adapter(adapter);
    let admission = super::admission::RequestAdmissionMiddlewareState::new(
        controller,
        state.usage_recorder.clone(),
        adapter.platform(),
    );
    Some(
        Router::new()
            .route(
                "/generate",
                post(generate).layer(middleware::from_fn_with_state(
                    admission,
                    super::admission::request_admission_middleware,
                )),
            )
            .route("/count", post(super::local_endpoints::count_tokens))
            .route("/models", get(super::local_endpoints::get_models))
            .route("/model/{model_id}", get(super::local_endpoints::get_model))
            .layer(middleware::from_fn_with_state(
                state.clone(),
                super::route_context::route_middleware,
            ))
            .with_state(state),
    )
}

async fn generate(
    State(mut state): State<AppState>,
    axum::extract::Extension(endpoint): axum::extract::Extension<
        crate::common::contracts::ingress::ProtocolEndpoint,
    >,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    attribution: Option<axum::extract::Extension<super::admission::RequestRejectionAttribution>>,
    body: super::body::IngressBody,
) -> Response {
    state.request_context = Some(endpoint.context);
    super::entry::post_messages(State(state), OriginalUri(uri), headers, attribution, body).await
}

// dispatch现auth+allowedRoutes通过后，替换固定503：
async fn dispatch_ready(
    routers: ProtocolRouters,
    mut request: Request,
    endpoint: crate::common::contracts::ingress::ProtocolEndpoint,
    identity: crate::common::auth::RequestApiKeyIdentity,
) -> Response {
    use crate::common::contracts::ingress::IngressAction;
    let Some(router) = routers.gemini else {
        return public_error(
            StatusCode::SERVICE_UNAVAILABLE,
            crate::common::public_error::PUBLIC_PROVIDER_NOT_READY_MESSAGE,
        );
    };
    let action = endpoint.action;
    // get_model实际取Extension模型，不把decode后值再拼URI，内部id只是路由占位。
    let internal = match action {
        IngressAction::Generate => "/generate",
        IngressAction::CountTokens => "/count",
        IngressAction::ListModels => "/models",
        IngressAction::GetModel => "/model/selected",
        IngressAction::Hello => return public_error(StatusCode::NOT_FOUND, "Not Found"),
    };
    let original = request
        .extensions()
        .get::<OriginalUri>()
        .map(|value| value.0.clone())
        .unwrap_or_else(|| request.uri().clone());
    let query = original
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    *request.uri_mut() = format!("{internal}{query}").parse().unwrap();
    request.extensions_mut().insert(OriginalUri(original));
    request.extensions_mut().insert(identity);
    request.extensions_mut().insert(endpoint);
    let mut response = router.oneshot(request).await.unwrap();
    if !response.headers().contains_key("request-id") {
        crate::platform::adapter(Platform::Gemini)
            .error_renderer()
            .insert_request_id_headers(response.headers_mut(), &envelope::request_id());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
        routing::get,
    };
    use std::sync::Arc;

    /// `gemini = true`：在默认的 Claude 路由之外加上 Gemini 路由 `/gemini`、`/gemini/cc`、`/gemini/ha`；
    /// 否则只有默认的 Claude 路由。
    fn state(gemini: bool) -> AppState {
        let state = AppState::new(
            Arc::new(crate::common::auth::RequestApiKeyStore::new(["g2-key"])),
            Arc::new(crate::usage::UsageRecorder::new(10)),
            Arc::new(crate::shaping::tracker::PromptCacheTracker::default()),
            Arc::new(crate::shaping::creation_control::PromptCacheCreationController::default()),
        );
        if gemini {
            state.runtime.install_local(|config| {
                for prefix in ["/gemini", "/gemini/cc", "/gemini/ha"] {
                    config.routes.route_mut(prefix);
                }
            });
        }
        state
    }

    async fn send(
        state: AppState,
        path: &str,
        header: Option<(&str, &str)>,
    ) -> (StatusCode, serde_json::Value) {
        let claude = Router::new()
            .route(
                "/claude/v1/models",
                get(|| async { axum::Json(serde_json::json!({"claude":true})) }),
            )
            .fallback(|| async {
                (
                    StatusCode::NOT_FOUND,
                    axum::Json(serde_json::json!({"claudeFallback":true})),
                )
            });
        let app = compose(claude, state);
        let mut request = Request::builder().uri(path);
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let response = app
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 10000).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn gemini_disabled_and_registered_entries_use_protocol_errors() {
        // Claude 路由不接 Gemini 协议；没有配 Gemini 路由时 /gemini 下也是 404。都按 Gemini 的格式应答。
        for gemini in [false, true] {
            for prefix in ["/claude", "/claude/cc", "/claude/ha", "/claude/na"] {
                let (code, body) =
                    send(state(gemini), &format!("{prefix}/v1beta/models"), None).await;
                assert_eq!(code, StatusCode::NOT_FOUND, "{prefix}");
                assert_eq!(body["error"]["status"], "NOT_FOUND");
            }
        }
        for prefix in ["/gemini", "/gemini/cc"] {
            let (code, body) = send(state(false), &format!("{prefix}/v1beta/models"), None).await;
            assert_eq!(code, StatusCode::NOT_FOUND, "{prefix}");
            assert_eq!(body["error"]["status"], "NOT_FOUND");
        }
        for prefix in ["/gemini", "/gemini/cc"] {
            let (code, body) = send(
                state(true),
                &format!("{prefix}/v1beta/models"),
                Some(("x-goog-api-key", "g2-key")),
            )
            .await;
            assert_eq!(code, StatusCode::OK, "{prefix}");
            assert_eq!(body["models"], serde_json::json!([]));
            let (code, body) = send(state(true), &format!("{prefix}/v1beta/models"), None).await;
            assert_eq!(code, StatusCode::UNAUTHORIZED, "{prefix}");
            assert_eq!(body["error"]["status"], "UNAUTHENTICATED");
        }
    }

    #[tokio::test]
    async fn shared_models_follow_the_route_platform_and_never_fall_back_on_empty_key() {
        // Claude 路由：不管凭证怎么带、有没有配 Gemini 路由，模型列表都由 Claude 协议应答。
        for gemini in [false, true] {
            for (path, header) in [
                (
                    "/claude/v1/models",
                    Some(("authorization", "Bearer g2-key")),
                ),
                ("/claude/v1/models?key=g2-key", None),
                ("/claude/v1/models", Some(("x-goog-api-key", "g2-key"))),
            ] {
                let (code, body) = send(state(gemini), path, header).await;
                assert_eq!(code, StatusCode::OK, "{path}");
                assert_eq!(body["claude"], true, "{path}");
            }
        }
        // Gemini 路由：同一个接口路径返回 Gemini 的模型列表，三种带 Key 方式都认。
        for (path, header) in [
            (
                "/gemini/v1/models",
                Some(("authorization", "Bearer g2-key")),
            ),
            ("/gemini/v1/models?key=g2-key", None),
            ("/gemini/v1/models", Some(("x-goog-api-key", "g2-key"))),
            (
                "/gemini/cc/v1/models",
                Some(("authorization", "Bearer g2-key")),
            ),
        ] {
            let (code, body) = send(state(true), path, header).await;
            assert_eq!(code, StatusCode::OK, "{path}");
            assert_eq!(body["models"], serde_json::json!([]), "{path}");
            assert!(body.get("claude").is_none(), "{path}");
        }
        let (code, body) = send(
            state(true),
            "/gemini/v1/models?key=g2-key",
            Some(("x-goog-api-key", "")),
        )
        .await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["status"], "UNAUTHENTICATED");
        let (code, body) = send(state(true), "/gemini/v1/models", None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["status"], "UNAUTHENTICATED");
        // /gemini 下的地址归 Gemini 协议，即使这条路由没有配：共用路径也按 Gemini 的格式返回 404，
        // 不会落到 Claude。
        for path in ["/gemini/v1/models", "/gemini/cc/v1/models/some-model"] {
            let (code, body) =
                send(state(false), path, Some(("authorization", "Bearer g2-key"))).await;
            assert_eq!(code, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body["error"]["status"], "NOT_FOUND", "{path}");
        }
    }

    #[tokio::test]
    async fn shared_models_are_decided_per_route_when_platforms_are_mixed() {
        // /claude 是 Claude 路由，/gemini/cc 是 Gemini 路由：用同一把 Key、同一种带法，结果跟着路由走。
        let mixed = state(false);
        mixed.runtime.install_local(|config| {
            config.routes.route_mut("/gemini/cc");
        });
        for header in [
            Some(("authorization", "Bearer g2-key")),
            Some(("x-goog-api-key", "g2-key")),
        ] {
            let (code, body) = send(mixed.clone(), "/claude/v1/models", header).await;
            assert_eq!(code, StatusCode::OK);
            assert_eq!(body["claude"], true);
            let (code, body) = send(mixed.clone(), "/gemini/cc/v1/models", header).await;
            assert_eq!(code, StatusCode::OK);
            assert_eq!(body["models"], serde_json::json!([]));
        }
        // 模型详情同理：Gemini 路由上用 Gemini 协议的错误体应答。
        let (code, body) = send(
            mixed.clone(),
            "/gemini/cc/v1/models/not-a-listed-model",
            Some(("authorization", "Bearer g2-key")),
        )
        .await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["status"], "NOT_FOUND");
        // Gemini 路由停用后，共用路径仍按 Gemini 协议返回 404，不会落到 Claude。
        mixed.runtime.install_local(|config| {
            config.routes.route_mut("/gemini/cc").enabled = false;
        });
        let (code, body) = send(
            mixed,
            "/gemini/cc/v1/models",
            Some(("authorization", "Bearer g2-key")),
        )
        .await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["status"], "NOT_FOUND");
    }

    #[tokio::test]
    async fn disabled_platform_precedes_model_validation_and_missing_routes_stay_unavailable() {
        let app_state = state(false);
        for path in [
            "/claude/v1beta/models/",
            "/claude/v1beta/models/%FF",
            "/claude/cc/v1beta/models/%00",
            "/claude/missing/v1beta/models",
            "/gemini/v1beta/models/%FF",
            "/gemini/missing/v1beta/models",
        ] {
            let (status, body) = send(app_state.clone(), path, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body["error"]["status"], "NOT_FOUND");
        }
        let enabled = state(true);
        let (status, _) = send(enabled.clone(), "/gemini/v1beta/models/%FF", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // 没有配的路由名：即使默认路由 /gemini 开着也是 404，不会当成默认路由的请求。
        for path in [
            "/gemini/missing/v1beta/models?key=g2-key",
            "/claude/missing/v1beta/models?key=g2-key",
        ] {
            let (status, _) = send(enabled.clone(), path, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        enabled.runtime.install_local(|config| {
            config.routes.route_mut("/gemini/team");
        });
        let (status, _) = send(enabled, "/gemini/team/v1beta/models?key=g2-key", None).await;
        assert_eq!(status, StatusCode::OK);
    }

    /// 不在任何平台命名空间里的地址（包括不带平台的旧地址）不归 Gemini 协议，走通用的 404；
    /// 即使配了 Gemini 路由、带着有效的 Key 也一样。
    #[tokio::test]
    async fn addresses_outside_the_platform_namespaces_are_not_dispatched() {
        for gemini in [false, true] {
            for path in [
                "/v1beta/models",
                "/v1beta/models/gemini-x:generateContent?key=g2-key",
                "/v1/models",
                "/v1/models?key=g2-key",
                "/cc/v1beta/models",
                "/cc/v1/models",
                "/dfcache/team/v1beta/models",
                "/geminix/v1beta/models",
                "/claudex/v1/models",
                "/",
            ] {
                let (code, body) =
                    send(state(gemini), path, Some(("x-goog-api-key", "g2-key"))).await;
                assert_eq!(code, StatusCode::NOT_FOUND, "{path}");
                assert_eq!(body["claudeFallback"], true, "{path}");
            }
        }
    }

    #[tokio::test]
    async fn platform_authentication_enforces_allowed_routes_before_availability() {
        let restricted = state(true);
        restricted.runtime.install_local(|config| {
            config.request_api_key_policies = vec![crate::config::RequestApiKeyPolicy {
                api_key: "g2-key".into(),
                allowed_routes: vec!["/gemini/cc".into()],
                name: String::new(),
                enabled: true,
                request_admission: None,
                usage_limits: Vec::new(),
            }];
        });
        for (path, expected) in [
            ("/gemini/cc/v1beta/models?key=g2-key", StatusCode::OK),
            ("/gemini/ha/v1beta/models?key=g2-key", StatusCode::FORBIDDEN),
            ("/gemini/v1beta/models?key=g2-key", StatusCode::FORBIDDEN),
            (
                "/gemini/ha/v1beta/models?key=wrong",
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            let (status, body) = send(restricted.clone(), path, None).await;
            assert_eq!(status, expected, "{path}: {body}");
        }
    }
}
