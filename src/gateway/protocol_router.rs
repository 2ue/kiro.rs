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
    let ingress = crate::platform::downstream_protocol(Platform::Gemini).unwrap();
    if !ingress.owns_request(request.method(), uri, request.headers()) {
        return routers.claude.oneshot(request).await.unwrap();
    }
    let config = routers.state.runtime.snapshot();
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

fn public_error(status: StatusCode, message: &str) -> Response {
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

    fn state(enabled: bool) -> AppState {
        let state = AppState::new(
            Arc::new(crate::common::auth::RequestApiKeyStore::new(["g2-key"])),
            Arc::new(crate::usage::UsageRecorder::new(10)),
            Arc::new(crate::shaping::tracker::PromptCacheTracker::default()),
            Arc::new(crate::shaping::creation_control::PromptCacheCreationController::default()),
        );
        state.runtime.install_local(|config| {
            for route in &mut config.routes.routes {
                route.platforms.gemini.enabled = enabled;
            }
        });
        state
    }

    async fn send(
        state: AppState,
        path: &str,
        header: Option<(&str, &str)>,
    ) -> (StatusCode, serde_json::Value) {
        let claude = Router::new().route(
            "/v1/models",
            get(|| async { axum::Json(serde_json::json!({"claude":true})) }),
        );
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
        for prefix in ["", "/cc", "/ha", "/na"] {
            let (code, body) = send(state(false), &format!("{prefix}/v1beta/models"), None).await;
            assert_eq!(code, StatusCode::NOT_FOUND);
            assert_eq!(body["error"]["status"], "NOT_FOUND");
        }
        let (code, body) = send(
            state(true),
            "/v1beta/models",
            Some(("x-goog-api-key", "g2-key")),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["models"], serde_json::json!([]));
        let (code, body) = send(state(true), "/v1beta/models", None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["status"], "UNAUTHENTICATED");
    }

    #[tokio::test]
    async fn shared_models_select_protocol_before_auth_and_never_fall_back_on_empty_key() {
        let (code, body) = send(
            state(false),
            "/v1/models",
            Some(("authorization", "Bearer g2-key")),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["claude"], true);
        let (code, body) = send(state(true), "/v1/models?key=g2-key", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["models"], serde_json::json!([]));
        let (code, body) = send(
            state(true),
            "/v1/models?key=g2-key",
            Some(("x-goog-api-key", "")),
        )
        .await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["status"], "UNAUTHENTICATED");
        let (code, body) = send(state(false), "/v1/models?key=g2-key", None).await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["status"], "NOT_FOUND");
    }

    #[tokio::test]
    async fn disabled_platform_precedes_model_validation_and_missing_routes_stay_unavailable() {
        let app_state = state(false);
        for path in [
            "/v1beta/models/",
            "/v1beta/models/%FF",
            "/cc/v1beta/models/%00",
            "/dfcache/missing/v1beta/models",
        ] {
            let (status, body) = send(app_state.clone(), path, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body["error"]["status"], "NOT_FOUND");
        }
        let enabled = state(true);
        let (status, _) = send(enabled.clone(), "/v1beta/models/%FF", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(
            enabled.clone(),
            "/dfcache/missing/v1beta/models?key=g2-key",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        enabled.runtime.install_local(|config| {
            config
                .routes
                .route_mut("/dfcache/team")
                .platforms
                .gemini
                .enabled = true;
        });
        let (status, _) = send(enabled, "/dfcache/team/v1beta/models?key=g2-key", None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn platform_authentication_enforces_allowed_routes_before_availability() {
        let restricted = state(true);
        restricted.runtime.install_local(|config| {
            config.request_api_key_policies = vec![crate::config::RequestApiKeyPolicy {
                api_key: "g2-key".into(),
                allowed_routes: vec!["/cc".into()],
                name: String::new(),
                enabled: true,
                request_admission: None,
                usage_limits: Vec::new(),
            }];
        });
        for (path, expected) in [
            ("/cc/v1beta/models?key=g2-key", StatusCode::OK),
            ("/ha/v1beta/models?key=g2-key", StatusCode::FORBIDDEN),
            ("/v1beta/models?key=g2-key", StatusCode::FORBIDDEN),
            ("/ha/v1beta/models?key=wrong", StatusCode::UNAUTHORIZED),
        ] {
            let (status, body) = send(restricted.clone(), path, None).await;
            assert_eq!(status, expected, "{path}: {body}");
        }
    }
}
