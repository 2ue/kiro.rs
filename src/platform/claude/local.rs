//! Claude 本地模型目录渲染和 token 计数。

use std::collections::HashMap;

use axum::{
    Json,
    extract::{FromRequest, Request},
    response::{IntoResponse, Response},
};

use crate::common::contracts::ingress::IngressError;
use crate::common::contracts::models::{
    CatalogModel, ModelCapabilityItem, ModelListQuery, ModelResolutionSource,
};
use crate::config::{ModelMappingConfig, ModelResolutionMode};
use crate::platform::features::PlatformFuture;
use crate::platform::local::{CountTokensContext, LocalEndpointRenderer, LocalRequest};

use super::models::{
    model_created_at, standard_listing_id, standardize_model_listing, strip_model_compat_suffixes,
};
use super::types::{CountTokensRequest, CountTokensResponse, Model, ModelsQuery, ModelsResponse};

pub(crate) fn protocol_model(model: CatalogModel) -> Model {
    Model {
        listed: model.listed,
        id: model.id,
        object: "model".to_string(),
        created: model.created,
        created_at: super::types::model_created_at_rfc3339(model.created),
        owned_by: "anthropic".to_string(),
        display_name: model.display_name,
        model_type: "model".to_string(),
        max_tokens: model.max_tokens,
        max_input_tokens: model.max_input_tokens,
        context_window: model.context_window,
    }
}

fn catalog_model(model: Model) -> CatalogModel {
    CatalogModel {
        listed: model.listed,
        id: model.id,
        created: model.created,
        display_name: model.display_name,
        max_tokens: model.max_tokens,
        max_input_tokens: model.max_input_tokens,
        context_window: model.context_window,
    }
}

pub(crate) fn all_models(entries: &[ModelCapabilityItem]) -> Vec<Model> {
    let mut models = HashMap::new();
    for item in entries {
        let created = model_created_at(&item.model);
        let max_tokens = item.max_output_tokens.unwrap_or(64_000).max(1);
        let max_input_tokens = item.max_input_tokens.filter(|tokens| *tokens > 0);
        models.insert(
            item.model.clone(),
            Model {
                listed: item.listed,
                id: item.model.clone(),
                object: "model".to_string(),
                created,
                created_at: super::types::model_created_at_rfc3339(created),
                owned_by: "anthropic".to_string(),
                display_name: item.display_name.clone(),
                model_type: "model".to_string(),
                max_tokens,
                max_input_tokens,
                context_window: max_input_tokens,
            },
        );
    }
    let mut models: Vec<Model> = models.into_values().collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

impl LocalEndpointRenderer for super::ClaudeAdapter {
    fn listed_models(&self, entries: &[ModelCapabilityItem]) -> Vec<CatalogModel> {
        standardize_model_listing(
            all_models(entries)
                .into_iter()
                .filter(|model| model.listed)
                .collect(),
        )
        .into_iter()
        .map(catalog_model)
        .collect()
    }

    fn listed_model(
        &self,
        entries: &[ModelCapabilityItem],
        requested_model: &str,
    ) -> Option<CatalogModel> {
        let models = self.listed_models(entries);
        let requested =
            crate::common::model_id::normalize_model_id(requested_model).unwrap_or_default();
        let (base, _) = strip_model_compat_suffixes(&requested);
        let direct = [requested.clone(), base.clone()];
        if let Some(model) = direct
            .iter()
            .find_map(|id| models.iter().find(|model| &model.id == id))
        {
            return Some(model.clone());
        }
        let upstream_ids = entries
            .iter()
            .map(|item| item.model.clone())
            .collect::<Vec<_>>();
        let resolution = super::models::resolve_model_with_catalog_mapping_and_mode(
            &base,
            &upstream_ids,
            ModelResolutionMode::Compatible,
            &ModelMappingConfig::default(),
        );
        if resolution.source == ModelResolutionSource::Unsupported {
            return None;
        }
        let listing_id = standard_listing_id(resolution.upstream_model.as_deref()?)?;
        models.into_iter().find(|model| model.id == listing_id)
    }

    fn models_list(&self, entries: Vec<CatalogModel>, query: &ModelListQuery) -> Response {
        Json(ModelsResponse::paginate(
            entries.into_iter().map(protocol_model).collect(),
            &ModelsQuery {
                limit: query.limit,
                after_id: query.after_id.clone(),
                before_id: query.before_id.clone(),
            },
        ))
        .into_response()
    }

    fn model_get(&self, entry: CatalogModel) -> Response {
        Json(protocol_model(entry)).into_response()
    }

    fn decode_count_tokens<'a>(
        &'a self,
        request: Request,
    ) -> PlatformFuture<'a, Result<LocalRequest, Response>> {
        Box::pin(async move {
            Json::<CountTokensRequest>::from_request(request, &())
                .await
                .map(|Json(payload)| Box::new(payload) as LocalRequest)
                .map_err(IntoResponse::into_response)
        })
    }

    fn count_tokens<'a>(
        &'a self,
        context: CountTokensContext<'a>,
        input: LocalRequest,
    ) -> PlatformFuture<'a, Result<Response, IngressError>> {
        Box::pin(async move {
            let mut payload = *input.downcast::<CountTokensRequest>().map_err(|_| {
                IngressError::invalid(
                    "count_tokens input does not match the selected protocol",
                    "local_input_mismatch",
                )
            })?;
            tracing::info!(
                endpoint = context.endpoint,
                model = %payload.model,
                message_count = %payload.messages.len(),
                "Received POST messages/count_tokens request"
            );
            if context.apply_prompt_injections {
                super::features::prompt_injection::apply_to_system(
                    &mut payload.system,
                    context.injections,
                );
            }
            let _multimodal_report = if let Some(image_processing) = context.image_processing {
                match super::features::image_processing::prepare_multimodal_message_sources(
                    &mut payload.messages,
                    None,
                    image_processing,
                )
                .await
                {
                    Ok(report) => Some(report),
                    Err(message) => {
                        tracing::warn!("count_tokens 多模态 source 处理失败: {}", message);
                        return Err(
                            super::features::apply::entry_error_from_multimodal_preprocessing(
                                message,
                            ),
                        );
                    }
                }
            } else {
                None
            };
            let total_tokens = super::tokens::count_request_tokens(
                payload.system.as_deref(),
                &payload.messages,
                payload.tools.as_deref(),
            );
            let input_tokens = total_tokens.max(1) as i32;
            if let Some(request_id) = context.capture_request_id {
                (context.record_result)(
                    Some(request_id),
                    context.endpoint,
                    &payload.model,
                    input_tokens,
                );
            }
            let mut response = Json(CountTokensResponse { input_tokens }).into_response();
            if let Some(request_id) = context.capture_request_id {
                response.extensions_mut().insert(
                    crate::common::contracts::ingress::CaptureRequestId(request_id.to_string()),
                );
            }
            Ok(response)
        })
    }
}
