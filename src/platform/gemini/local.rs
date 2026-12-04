use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{FromRequest, OriginalUri, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::common::contracts::errors::PublicError;
use crate::common::contracts::ingress::{CaptureRequestId, IngressAction, IngressError};
use crate::common::contracts::models::{CatalogModel, ModelCapabilityItem, ModelListQuery};
use crate::common::contracts::platform::Platform;
use crate::platform::errors::{DownstreamErrorRenderer, ProtocolIdKind};
use crate::platform::features::PlatformFuture;
use crate::platform::local::{CountTokensContext, LocalEndpointRenderer, LocalRequest};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiLocalEndpoints;
pub(crate) static GEMINI_LOCAL_ENDPOINTS: GeminiLocalEndpoints = GeminiLocalEndpoints;

struct GeminiCountTokensRequest {
    body: Value,
    model: String,
}

fn normalize(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    model.strip_prefix("models/").unwrap_or(&model).to_string()
}

fn entry(model: CatalogModel) -> Value {
    json!({
        "name": format!("models/{}", model.id),
        "baseModelId": model.id,
        "version": "",
        "displayName": model.display_name,
        "description": "",
        "inputTokenLimit": model.max_input_tokens,
        "outputTokenLimit": model.max_tokens,
        "supportedGenerationMethods": ["generateContent", "streamGenerateContent", "countTokens"],
    })
}

fn rejection(status: StatusCode) -> Response {
    let renderer = super::errors::GeminiDownstreamErrorRenderer;
    super::errors::render_error(
        &PublicError {
            status,
            error_type: String::new(),
            message: crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE.into(),
            headers: Vec::new(),
        },
        &renderer.new_id(ProtocolIdKind::Request),
    )
}

impl LocalEndpointRenderer for GeminiLocalEndpoints {
    fn listed_models(&self, entries: &[ModelCapabilityItem]) -> Vec<CatalogModel> {
        let mut models = BTreeMap::new();
        for model in entries
            .iter()
            .filter(|model| model.platform == Platform::Gemini && model.listed)
        {
            let id = normalize(&model.model);
            if id.is_empty() {
                continue;
            }
            models.insert(
                id.clone(),
                CatalogModel {
                    listed: true,
                    id,
                    created: 0,
                    display_name: model.display_name.clone(),
                    max_tokens: model.max_output_tokens.unwrap_or(0).max(0),
                    max_input_tokens: model.max_input_tokens.map(|tokens| tokens.max(0)),
                    context_window: model.max_input_tokens.map(|tokens| tokens.max(0)),
                },
            );
        }
        models.into_values().collect()
    }

    fn listed_model(
        &self,
        entries: &[ModelCapabilityItem],
        requested: &str,
    ) -> Option<CatalogModel> {
        let id = normalize(requested);
        self.listed_models(entries)
            .into_iter()
            .find(|model| model.id == id)
    }

    fn models_list(&self, entries: Vec<CatalogModel>, _query: &ModelListQuery) -> Response {
        let models = entries
            .into_iter()
            .filter(|model| model.listed)
            .map(entry)
            .collect::<Vec<_>>();
        Json(json!({"models": models})).into_response()
    }

    fn model_get(&self, model: CatalogModel) -> Response {
        Json(entry(model)).into_response()
    }

    fn decode_count_tokens<'a>(
        &'a self,
        request: Request,
    ) -> PlatformFuture<'a, Result<LocalRequest, Response>> {
        Box::pin(async move {
            let uri = request
                .extensions()
                .get::<OriginalUri>()
                .map(|uri| uri.0.clone())
                .unwrap_or_else(|| request.uri().clone());
            let endpoint = super::ingress::resolve_endpoint(request.method(), &uri)
                .map_err(|error| rejection(error.status))?;
            if endpoint.action != IngressAction::CountTokens {
                return Err(rejection(StatusCode::NOT_FOUND));
            }
            let Json(body) = Json::<Value>::from_request(request, &())
                .await
                .map_err(|error| rejection(error.status()))?;
            if !body.is_object()
                || body
                    .get("generateContentRequest")
                    .is_some_and(|value| !value.is_object())
            {
                return Err(rejection(StatusCode::BAD_REQUEST));
            }
            Ok(Box::new(GeminiCountTokensRequest {
                body,
                model: endpoint.requested_model.unwrap_or_default(),
            }) as LocalRequest)
        })
    }

    fn count_tokens<'a>(
        &'a self,
        context: CountTokensContext<'a>,
        input: LocalRequest,
    ) -> PlatformFuture<'a, Result<Response, IngressError>> {
        Box::pin(async move {
            let request =
                input
                    .downcast::<GeminiCountTokensRequest>()
                    .map_err(|_| IngressError {
                        status: StatusCode::BAD_REQUEST,
                        error_type: "invalid_request_error",
                        message: crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE
                            .to_string(),
                        reason: "local_input_mismatch",
                        original_effort: None,
                    })?;
            let tokens = super::shaping_inputs::input_tokens(&request.body).max(1);
            if let Some(request_id) = context.capture_request_id {
                (context.record_result)(Some(request_id), context.endpoint, &request.model, tokens);
            }
            let mut response = Json(json!({"totalTokens":tokens})).into_response();
            if let Some(request_id) = context.capture_request_id {
                response
                    .extensions_mut()
                    .insert(CaptureRequestId(request_id.to_string()));
                super::errors::GeminiDownstreamErrorRenderer
                    .insert_request_id_headers(response.headers_mut(), request_id);
            }
            Ok(response)
        })
    }
}

#[cfg(test)]
#[path = "tests/local.rs"]
mod tests;
