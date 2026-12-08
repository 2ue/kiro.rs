//! 平台入口 API Key 认证与路由权限校验。

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::Response,
};

use crate::common::auth;

use crate::gateway::state::AppState;

use super::envelope;

/// API Key 认证中间件
pub async fn auth_middleware(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let presented_key = state
        .adapter
        .ingress()
        .extract_downstream_key(request.headers());
    let key_present = presented_key.is_some();
    let identity = presented_key.and_then(|key| state.request_api_keys.authenticate(&key));
    match identity {
        Some(identity) => {
            let config = state.runtime.snapshot();
            let endpoint = request
                .extensions()
                .get::<axum::extract::OriginalUri>()
                .map(|uri| uri.0.path())
                .unwrap_or_else(|| request.uri().path());
            if let Some(policy) = config
                .request_api_key_policies()
                .iter()
                .find(|policy| auth::request_api_key_id(&policy.api_key) == identity.stable_id())
                .filter(|policy| !policy.allowed_routes.is_empty())
            {
                let prefix = config
                    .compiled_routes
                    .as_ref()
                    .and_then(|routes| routes.match_endpoint(endpoint))
                    .map(|route| route.config.prefix.as_str());
                let allowed = prefix.is_some_and(|prefix| {
                    policy
                        .allowed_routes
                        .iter()
                        .any(|rule| crate::config::routes::normalize_route_prefix(rule) == prefix)
                });
                if !allowed {
                    return envelope::error_response(
                        StatusCode::FORBIDDEN,
                        "permission_error",
                        "API key is not allowed to access this route",
                    );
                }
            }
            request.extensions_mut().insert(identity);
            let mut response = next.run(request).await;
            if !response.headers().contains_key("request-id") {
                let request_id = envelope::request_id();
                envelope::insert_request_id_headers(response.headers_mut(), &request_id);
            }
            response
        }
        _ => {
            let request_id = envelope::request_id();
            // Only record whether a key was presented; the key itself never reaches the log.
            tracing::warn!(
                request_id = %request_id,
                method = %request.method(),
                path = %request.uri().path(),
                key_present,
                "请求 API Key 认证失败"
            );
            envelope::error_response_with_id(
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "Invalid API key",
                &request_id,
            )
        }
    }
}

/// CORS 中间件层
///
/// **安全说明**：当前配置允许所有来源（Any），这是为了支持公开 API 服务。
/// 如果需要更严格的安全控制，请根据实际需求配置具体的允许来源、方法和头信息。
///
/// # 配置说明
/// - `allow_origin(Any)`: 允许任何来源的请求
/// - `allow_methods(Any)`: 允许任何 HTTP 方法
/// - `allow_headers(Any)`: 允许任何请求头
pub fn cors_layer() -> tower_http::cors::CorsLayer {
    use tower_http::cors::{Any, CorsLayer};

    CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{Router, routing::get};
    use tower::ServiceExt;

    use crate::common::auth::RequestApiKeyStore;
    use crate::shaping::creation_control::PromptCacheCreationController;
    use crate::shaping::tracker::PromptCacheTracker;
    use crate::usage::UsageRecorder;

    use super::*;

    const JSON_413_BODY: &str = r#"{"source":"upstream","kind":"json-413"}"#;
    const TEXT_413_BODY: &str = "upstream plaintext 413";
    const UNTYPED_413_BODY: &str = "handler untyped 413";

    fn test_state() -> AppState {
        AppState::new(
            Arc::new(RequestApiKeyStore::new(["middleware-413-key"])),
            Arc::new(UsageRecorder::new(10)),
            Arc::new(PromptCacheTracker::default()),
            Arc::new(PromptCacheCreationController::default()),
        )
    }

    #[tokio::test]
    async fn admin_allowed_routes_rejects_disallowed_route_with_permission_error() {
        let state = test_state();
        state.runtime.install_local(|config| {
            config.request_api_key_policies = vec![crate::config::RequestApiKeyPolicy {
                api_key: "middleware-413-key".into(),
                name: "restricted".into(),
                enabled: true,
                request_admission: None,
                usage_limits: vec![],
                allowed_routes: vec!["claude/cc/".into()],
            }];
        });
        let app = Router::new()
            .route("/claude/cc/v1/messages", get(|| async { "ok" }))
            .route("/claude/ha/v1/messages", get(|| async { "ok" }))
            .route("/claude/v1/messages", get(|| async { "ok" }))
            .route("/v1/messages", get(|| async { "ok" }))
            .route("/cc/v1/messages", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(state, auth_middleware));
        for (path, expected) in [
            ("/claude/cc/v1/messages", StatusCode::OK),
            ("/claude/ha/v1/messages", StatusCode::FORBIDDEN),
            // 默认路由 /claude 与 /claude/cc 是两条路由：只允许 /claude/cc 的 Key 不能访问默认路由。
            ("/claude/v1/messages", StatusCode::FORBIDDEN),
            // 不带平台的地址不属于任何路由，受限的 Key 一律拒绝。
            ("/v1/messages", StatusCode::FORBIDDEN),
            ("/cc/v1/messages", StatusCode::FORBIDDEN),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .header("x-api-key", "middleware-413-key")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if expected == StatusCode::FORBIDDEN {
                let body = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["error"]["type"], "permission_error");
            }
        }
    }

    async fn json_413() -> Response {
        Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header("x-origin-marker", "json")
            .body(Body::from(JSON_413_BODY))
            .unwrap()
    }

    async fn plaintext_413() -> Response {
        Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .header(
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8",
            )
            .header("x-origin-marker", "text")
            .body(Body::from(TEXT_413_BODY))
            .unwrap()
    }

    async fn untyped_413() -> Response {
        Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .header("x-origin-marker", "untyped")
            .body(Body::from(UNTYPED_413_BODY))
            .unwrap()
    }

    #[tokio::test]
    async fn auth_middleware_preserves_downstream_413_bodies_for_five_rounds() {
        let state = test_state();
        let app = Router::new()
            .route("/json", get(json_413))
            .route("/text", get(plaintext_413))
            .route("/untyped", get(untyped_413))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .with_state(state);

        for _ in 0..5 {
            for (path, expected_content_type, expected_marker, expected_body) in [
                ("/json", Some("application/json"), "json", JSON_413_BODY),
                (
                    "/text",
                    Some("text/plain; charset=utf-8"),
                    "text",
                    TEXT_413_BODY,
                ),
                ("/untyped", None, "untyped", UNTYPED_413_BODY),
            ] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri(path)
                            .header("x-api-key", "middleware-413-key")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
                assert_eq!(
                    response
                        .headers()
                        .get(axum::http::header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok()),
                    expected_content_type
                );
                assert_eq!(
                    response
                        .headers()
                        .get("x-origin-marker")
                        .and_then(|value| value.to_str().ok()),
                    Some(expected_marker)
                );
                let request_id = response
                    .headers()
                    .get("request-id")
                    .and_then(|value| value.to_str().ok())
                    .expect("middleware must add request-id")
                    .to_string();
                assert_eq!(
                    response
                        .headers()
                        .get("anthropic-request-id")
                        .and_then(|value| value.to_str().ok()),
                    Some(request_id.as_str())
                );
                let body = axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap();
                assert_eq!(body.as_ref(), expected_body.as_bytes());
            }
        }
    }
}
