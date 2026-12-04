//! 本地模型目录过滤与 token 计数编排。

use crate::common::contracts::models::CatalogModel;
use crate::gateway::{envelope, route_context::request_runtime_config, state::AppState};
#[cfg(test)]
use crate::platform::claude::{
    features::image_processing as body_processing, types::CountTokensRequest,
};
use crate::platform::local::{CountTokensContext, LocalRequest, ModelListQuery};
use axum::{
    extract::{FromRequest, OriginalUri, Path, Query, Request, State},
    http::{StatusCode, header},
    response::Response,
};

pub async fn get_models(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<ModelListQuery>,
) -> Response {
    models_list_response(&state, &query, uri.path()).await
}

pub async fn get_model(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    endpoint: Option<axum::extract::Extension<crate::common::contracts::ingress::ProtocolEndpoint>>,
    Path(params): Path<std::collections::HashMap<String, String>>,
) -> Response {
    let model_id = endpoint
        .as_ref()
        .and_then(|axum::extract::Extension(endpoint)| endpoint.requested_model.as_deref())
        .or_else(|| params.get("model_id").map(String::as_str))
        .unwrap_or_default();
    model_retrieve_response(&state, model_id, uri.path()).await
}

async fn route_models(state: &AppState, endpoint: &str) -> Vec<CatalogModel> {
    let config = state.runtime.snapshot();
    let Some(route) = config.routes.match_endpoint(endpoint) else {
        return Vec::new();
    };
    let Some(manager) = &state.account_manager else {
        return Vec::new();
    };
    manager
        .filter_route_models(
            state.adapter.platform(),
            route,
            endpoint,
            state.adapter.local_endpoints().listed_models(
                &state
                    .model_capabilities
                    .status_for_platform(state.adapter.platform())
                    .models,
            ),
        )
        .await
}

async fn models_list_response(
    state: &AppState,
    query: &ModelListQuery,
    endpoint: &str,
) -> Response {
    state
        .adapter
        .local_endpoints()
        .models_list(route_models(state, endpoint).await, query)
}

async fn model_retrieve_response(state: &AppState, model_id: &str, endpoint: &str) -> Response {
    let adapter = state.adapter;
    let listed = adapter.local_endpoints().listed_model(
        &state
            .model_capabilities
            .status_for_platform(state.adapter.platform())
            .models,
        model_id,
    );
    if let Some(model) = listed {
        if route_models(state, endpoint)
            .await
            .iter()
            .any(|entry| entry.id == model.id)
        {
            return adapter.local_endpoints().model_get(model);
        }
    }
    let renderer = adapter.error_renderer();
    let id = envelope::request_id();
    let error = renderer.prepare_public_error(
        crate::common::contracts::errors::PublicError {
            status: StatusCode::NOT_FOUND,
            error_type: "not_found_error".into(),
            message: crate::common::public_error::PUBLIC_MODEL_UNAVAILABLE_MESSAGE.into(),
            headers: Vec::new(),
        },
        &id,
        &id,
    );
    if adapter.platform() == crate::platform::Platform::Claude {
        return envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            format!("model: {model_id}"),
        );
    }
    renderer.render(&error, &id)
}

pub(crate) struct CountTokensBody(LocalRequest);

impl FromRequest<AppState> for CountTokensBody {
    type Rejection = Response;

    async fn from_request(request: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        state
            .adapter
            .local_endpoints()
            .decode_count_tokens(request)
            .await
            .map(Self)
    }
}

pub async fn count_tokens(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    CountTokensBody(input): CountTokensBody,
) -> Response {
    count_tokens_input_for_endpoint(state, input, uri.path()).await
}

#[cfg(test)]
pub(in crate::gateway) fn multimodal_preprocessing_error_response(message: String) -> Response {
    if body_processing::is_remote_multimodal_capacity_error(&message) {
        // 过载对外统一 529 overloaded_error；api_error 只留给真正的上游 5xx/未知错误。
        let mut response = envelope::error_response(
            StatusCode::from_u16(529).unwrap(),
            "overloaded_error",
            "Remote media processing is temporarily at capacity. Retry shortly.",
        );
        response.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("1"),
        );
        response
    } else {
        // 与 messages 入口的拒绝一致：文案末尾带请求编号，便于按日志定位。
        let request_id = envelope::request_id();
        envelope::error_response_with_id_and_headers(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            envelope::public_message_with_error_id(&message, &request_id),
            &request_id,
            [("x-error-id", request_id.clone())],
        )
    }
}

async fn count_tokens_input_for_endpoint(
    state: AppState,
    input: LocalRequest,
    endpoint: &str,
) -> Response {
    let capture_request_id = crate::diagnostics::capture::is_active().then(envelope::request_id);
    let runtime_config = request_runtime_config(&state);
    let injections = runtime_config.injections_for(endpoint);
    match state
        .adapter
        .local_endpoints()
        .count_tokens(
            CountTokensContext {
                endpoint,
                capture_request_id: capture_request_id.as_deref(),
                injections: &injections,
                apply_prompt_injections: runtime_config.prompt_injection.apply_to_count_tokens,
                image_processing: runtime_config.route_features_for(endpoint).image_processing,
                record_result: &|request_id, endpoint, model, input_tokens| {
                    crate::diagnostics::capture::record("count_tokens_result", request_id, || {
                        serde_json::json!({
                            "endpoint": endpoint,
                            "model": model,
                            "inputTokens": input_tokens,
                            "calculation": "local",
                        })
                    });
                },
            },
            input,
        )
        .await
    {
        Ok(response) => response,
        Err(error) => {
            if state.adapter.platform() == crate::platform::Platform::Claude {
                count_tokens_error_response(error)
            } else {
                let renderer = state.adapter.error_renderer();
                let id = envelope::request_id();
                let error = renderer.prepare_public_error(
                    crate::common::contracts::errors::PublicError {
                        status: error.status,
                        error_type: error.error_type.into(),
                        message: error.message,
                        headers: Vec::new(),
                    },
                    &id,
                    &id,
                );
                renderer.render(&error, &id)
            }
        }
    }
}

fn count_tokens_error_response(error: crate::common::contracts::ingress::IngressError) -> Response {
    if error.status.as_u16() == 529 {
        let mut response = envelope::error_response(error.status, error.error_type, error.message);
        response.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("1"),
        );
        response
    } else {
        let request_id = envelope::request_id();
        envelope::error_response_with_id_and_headers(
            error.status,
            error.error_type,
            envelope::public_message_with_error_id(&error.message, &request_id),
            &request_id,
            [("x-error-id", request_id.clone())],
        )
    }
}

#[cfg(test)]
pub(in crate::gateway) async fn count_tokens_for_endpoint(
    state: AppState,
    payload: CountTokensRequest,
    endpoint: &str,
) -> Response {
    count_tokens_input_for_endpoint(state, Box::new(payload), endpoint).await
}
