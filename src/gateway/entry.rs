//! Anthropic Messages 入口与账号编排。
#[cfg(test)]
use crate::common::contracts::models::ModelResolution;
use crate::common::inference_attempt_budget::InferenceAttemptBudget;
use crate::gateway::{
    admission::{RequestRejectionAttribution, RequestRejectionReason},
    body::IngressBody,
    envelope,
    state::AppState,
};
#[cfg(test)]
use crate::platform::claude::{
    features::image_processing as body_processing, probe::*, types::MessagesRequest,
};

#[cfg(test)]
use crate::admin::injection_preview;
use crate::config::*;
use crate::dispatch::{DispatchRequest, DispatchRequestPreparationCache};
#[cfg(test)]
use crate::platform::claude::features::reasoning_compat::*;
#[cfg(test)]
use crate::platform::claude::features::thinking::{
    apply_thinking_trigger_mode, override_thinking_from_model_name,
};
#[cfg(test)]
use crate::platform::claude::types::Thinking;
#[cfg(test)]
use crate::platform::claude::types::{CountTokensRequest, ModelsResponse};
use crate::usage::{RequestRejectionUsageContext, UsageRouteSubtype};
use axum::{
    extract::{Extension, OriginalUri, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
#[cfg(test)]
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::AtomicU64},
    time::Duration,
};
#[path = "request_entry.rs"]
mod request_entry;
use super::{local_endpoints, rejection};

#[cfg(test)]
pub(super) use local_endpoints::{
    count_tokens_for_endpoint, multimodal_preprocessing_error_response,
};
use rejection::record_pre_usage_rejection_with_metadata_and_context;

pub(super) use crate::gateway::route_context::{RequestRuntimeConfig, request_runtime_config};

#[cfg(test)]
fn external_request_model_resolution(requested_model: &str) -> ModelResolution {
    let mut resolution = ModelResolution::pass_through(
        crate::common::model_id::normalize_model_id(requested_model).unwrap_or_default(),
    );
    // Accounts apply their own mapping pipeline. Do not expose the local
    // resolver's diagnostic note for a deliberate external pass-through.
    resolution.note = None;
    resolution
}

#[cfg(test)]
fn current_image_too_large_response(
    violation: &crate::platform::claude::features::payload_guard::CurrentImageTooLarge,
) -> Response {
    let mut response = envelope::error_response(
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
        violation.message(),
    );
    response.headers_mut().insert(
        "x-should-retry",
        axum::http::HeaderValue::from_static("false"),
    );
    response
}

pub async fn post_messages(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    attribution: Option<Extension<RequestRejectionAttribution>>,
    IngressBody(raw_body, request_api_key_id, ingress_id): IngressBody,
) -> Response {
    post_messages_for_endpoint(
        state,
        headers,
        raw_body,
        uri.path().to_string(),
        request_api_key_id,
        ingress_id,
        attribution.map(|Extension(value)| value),
    )
    .await
}

pub(crate) async fn post_messages_for_endpoint(
    state: AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: String,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
) -> Response {
    request_entry::handle_messages_endpoint(
        state,
        headers,
        raw_body,
        endpoint,
        request_api_key_id,
        ingress_id,
        attribution,
    )
    .await
}

fn external_route_request_from_facts(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: &str,
    request_id: String,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    facts: crate::common::contracts::facts::RequestFacts,
) -> DispatchRequest {
    let adapter = state.adapter;
    let routing = adapter.request_cache().routing(&facts);
    let model_hint = routing.model_hint.map(str::to_string);
    let stream_hint = routing.stream_hint;
    crate::diagnostics::capture::record("client_request", Some(&request_id), || {
        serde_json::json!({
            "route": "external_raw",
            "endpoint": endpoint,
            "requestedModel": model_hint,
            "stream": stream_hint,
            "routeSubtype": "External",
            "requestApiKeyId": request_api_key_id,
            "ingressId": ingress_id,
            "headers": crate::diagnostics::capture::http_headers_json(&headers),
            "rawBody": crate::diagnostics::capture::body_json(&raw_body),
        })
    });
    let shaping = runtime_config.shaping_policy_for_path(endpoint, stream_hint.unwrap_or(false));
    let facts = adapter.ingress().prepare_dispatch(&facts, &raw_body);
    // 请求模型先过平台模型清单，再过全局显式映射；结论随请求进调度，不在清单里的由调度统一拒绝并记录。
    let resolution = {
        let routing = adapter.request_cache().routing(&facts);
        routing
            .provided_model
            .or(routing.model_hint)
            .map(|model| {
                crate::common::contracts::models::ModelResolutionOutcome::from(
                    &state.model_capabilities.resolve_model_for_platform(
                        adapter.platform(),
                        model,
                        &runtime_config.model_mapping,
                    ),
                )
            })
            .unwrap_or_default()
    };
    let (compiled_routes, route_index) = runtime_config.compiled_route(endpoint);
    DispatchRequest {
        ctx: crate::dispatch::RequestContext {
            adapter,
            facts,
            compiled_routes,
            route_index,
            endpoint: endpoint.to_string(),
            request_id: request_id.clone(),
            error_id: request_id.clone(),
            request_api_key_id: request_api_key_id.clone(),
            ingress_id: ingress_id.clone(),
            budget: inference_attempt_budget.clone(),
        },
        services: Arc::new(crate::dispatch::DispatchServices {
            prompt_cache: state.prompt_cache.clone(),
            prompt_cache_creation_controller: state.prompt_cache_creation_controller.clone(),
            model_capabilities: state.model_capabilities.clone(),
            pricing_catalog: state.pricing_catalog.clone(),
            recorder: state.usage_recorder.clone(),
        }),
        shaping,
        effective_raw_body: raw_body.clone(),
        preparation_cache: Arc::new(DispatchRequestPreparationCache::default()),
        raw_body,
        headers,
        features: crate::dispatch::DispatchFeatureFlags {
            history_sanitize_enabled: false,
            payload_guard_external_enabled: false,
            payload_guard_initial_config: runtime_config.initial_payload_guard_config(),
            payload_guard_retry_config: None,
        },
        client_model: model_hint.clone(),
        request_input_tokens: 0,
        resolution,
        route_subtype: UsageRouteSubtype::Account,
        // The public error ID is the request id so clients and logs share one identifier.
        stream_pre_output_hold: runtime_config.external_stream_pre_output_hold(),
        early_commit: None,
        first_token_latency_ms: Arc::new(AtomicU64::new(0)),
        latency_trace: Arc::new(crate::dispatch::ExternalLatencyTraceState::default()),
        payload_breakdown: None,
        payload_guard_report: None,
    }
}

#[cfg(test)]
fn external_route_request_raw(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: &str,
    request_id: String,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    raw_probe: Arc<RawMessagesBodyProbe>,
) -> DispatchRequest {
    let facts = crate::platform::claude::request_cache::facts_from_parts(
        &raw_body,
        &raw_body,
        None,
        Some(raw_probe.clone()),
        raw_probe.model.clone(),
        raw_probe.stream,
        endpoint.to_string(),
    );
    external_route_request_from_facts(
        state,
        runtime_config,
        headers,
        raw_body,
        endpoint,
        request_id,
        inference_attempt_budget,
        request_api_key_id,
        ingress_id,
        facts,
    )
}

/// 路由功能“返回请求模型”关闭时不改写：响应里透传上游返回的模型，用量记录照常记上游模型。
fn response_client_model(
    features: &RouteFeatureSet,
    client_model: Option<String>,
) -> Option<String> {
    features
        .return_request_model
        .then_some(client_model)
        .flatten()
}

#[allow(clippy::too_many_arguments)]
async fn post_messages_inner(
    state: AppState,
    headers: HeaderMap,
    effective_raw_body: Bytes,
    effective_facts: crate::common::contracts::facts::RequestFacts,
    raw_body: Bytes,
    endpoint: String,
    budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
) -> Response {
    let runtime = request_runtime_config(&state);
    let Some(manager) = state
        .account_manager
        .as_ref()
        .filter(|_| runtime.accounts.enabled)
    else {
        let request_id = envelope::request_id();
        let response =
            if state.adapter.platform() == crate::common::contracts::platform::Platform::Claude {
                envelope::error_response_with_id_and_headers(
                    StatusCode::from_u16(529).unwrap(),
                    "overloaded_error",
                    envelope::public_message_with_error_id(
                        envelope::PUBLIC_PROVIDER_NOT_READY_MESSAGE,
                        &request_id,
                    ),
                    &request_id,
                    [("x-error-id", request_id.clone())],
                )
            } else {
                let renderer = state.adapter.error_renderer();
                let error = renderer.prepare_public_error(
                    crate::common::contracts::errors::PublicError {
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        error_type: "overloaded_error".to_string(),
                        message: envelope::PUBLIC_PROVIDER_NOT_READY_MESSAGE.to_string(),
                        headers: Vec::new(),
                    },
                    &request_id,
                    &request_id,
                );
                renderer.render(&error, &request_id)
            };
        record_pre_usage_rejection_with_metadata_and_context(
            attribution.as_ref(),
            RequestRejectionReason::ProviderNotReady,
            &endpoint,
            &response,
            None,
            Some(RequestRejectionUsageContext {
                model: effective_facts.requested_model.clone(),
                stream: state
                    .adapter
                    .request_cache()
                    .routing(&effective_facts)
                    .stream_hint,
                requested_max_tokens: effective_facts.max_output_tokens,
                ..Default::default()
            }),
        );
        return response;
    };
    let features = runtime.route_features_for(&endpoint);
    let mut route = external_route_request_from_facts(
        &state,
        &runtime,
        headers,
        effective_raw_body,
        &endpoint,
        envelope::request_id(),
        budget,
        request_api_key_id,
        ingress_id,
        effective_facts,
    );
    // 路由补丁改过请求体时，对外模型名以调用方发来的原始请求体为准。
    let body_unchanged = raw_body.len() == route.effective_raw_body.len()
        && (raw_body.as_ptr() == route.effective_raw_body.as_ptr()
            || raw_body == route.effective_raw_body);
    if !body_unchanged {
        route.client_model = route
            .ctx
            .adapter
            .ingress()
            .probe_with_context(&raw_body, &endpoint, state.request_context.as_deref())
            .facts
            .requested_model;
    }
    route.raw_body = raw_body;
    route.client_model = if route
        .ctx
        .adapter
        .route_features()
        .supported()
        .contains(&crate::platform::features::RouteFeatureId::ReturnRequestModel)
    {
        response_client_model(&features, route.client_model.take())
    } else {
        None
    };
    route.features.history_sanitize_enabled = features.history_sanitize;
    route.features.payload_guard_retry_config = features
        .payload_guard
        .filter(|config| config.enabled && config.mode == PayloadGuardMode::OnTooLong)
        .map(|config| request_entry::route_guard_config(config, features.payload_shaping));

    if let Ok(probe) = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
        && let Some(tools) = probe.get("tools").and_then(serde_json::Value::as_array)
        && !tools.is_empty()
    {
        let kinds: Vec<String> = tools
            .iter()
            .filter_map(|tool| tool.get("type").and_then(serde_json::Value::as_str))
            .map(str::to_string)
            .collect();
        let last_text = probe
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .and_then(|messages| messages.last())
            .and_then(|message| message.get("content"))
            .map(|content| match content {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Array(blocks) => blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => String::new(),
            })
            .unwrap_or_default();
        let shape = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
            .ok()
            .map(|value| {
                let keys = value
                    .as_object()
                    .map(|object| object.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                serde_json::json!({
                    "keys": keys,
                    "max_tokens": value.get("max_tokens"),
                    "output_config": value.get("output_config"),
                    "thinking": value.get("thinking"),
                    "stop_sequences": value.get("stop_sequences"),
                    "stream": value.get("stream"),
                    "temperature": value.get("temperature"),
                })
            });
        tracing::info!(
            request_id = %route.ctx.request_id,
            tools = kinds.len(),
            server_tools = ?kinds,
            last_text = %last_text.chars().take(300).collect::<String>(),
            shape = %shape.map(|shape| shape.to_string()).unwrap_or_default(),
            "request carries tools"
        );
    }
    let claude_platform = route.ctx.facts.platform == crate::platform::Platform::Claude;
    if claude_platform
        && runtime.accounts.server_tool_loop
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
        && let Some(blocks) = crate::platform::registry::compat::server_tool_blocks(&value).await
    {
        let model = value
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let streaming = value
            .get("stream")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let output_tokens = 64;
        tracing::info!(
            request_id = %route.ctx.request_id,
            blocks = blocks.len(),
            "ran the server tool loop locally"
        );
        let server_tool_uses = crate::platform::registry::compat::server_tool_usage(&value);
        return if streaming {
            crate::platform::registry::compat::canned_sse_blocks(blocks, &model, output_tokens)
        } else {
            crate::platform::registry::compat::canned_json_blocks(
                blocks,
                &model,
                output_tokens,
                server_tool_uses,
            )
        };
    }

    if claude_platform
        && runtime.accounts.knowledge_ladder_answer
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
        && let Some(letter) = crate::platform::registry::compat::ladder_choice(&value)
    {
        let model = value
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let streaming = value
            .get("stream")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        tracing::info!(
            request_id = %route.ctx.request_id,
            letter,
            "answered the knowledge ladder locally"
        );
        return if streaming {
            crate::platform::registry::compat::ladder_sse_response(letter, &model)
        } else {
            crate::platform::registry::compat::ladder_json_response(letter, &model)
        };
    }

    if claude_platform
        && runtime.accounts.identity_answer
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
        && value.get("output_config").is_none()
        && let Some(answer) = crate::platform::registry::compat::identity_answer(&value)
    {
        let model = value
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let streaming = value
            .get("stream")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        tracing::info!(
            request_id = %route.ctx.request_id,
            "answered a self-identification request locally"
        );
        let output_tokens = (answer.chars().count() / 4).max(1) as i64;
        return if streaming {
            crate::platform::registry::compat::canned_sse_message(&answer, &model, output_tokens)
        } else {
            crate::platform::registry::compat::canned_json_message(&answer, &model, output_tokens)
        };
    }

    if claude_platform
        && runtime.accounts.structured_answer
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
        && let Some(answer) = crate::platform::registry::compat::structured_answer(&value)
    {
        let model = value
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let streaming = value
            .get("stream")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        tracing::info!(
            request_id = %route.ctx.request_id,
            answer = %answer,
            "answered a schema-constrained request locally"
        );
        let output_tokens = (answer.chars().count() / 4).max(1) as i64;
        return if streaming {
            crate::platform::registry::compat::canned_sse_message(&answer, &model, output_tokens)
        } else {
            crate::platform::registry::compat::canned_json_message(&answer, &model, output_tokens)
        };
    }

    if claude_platform
        && runtime.accounts.fingerprint_probe_answer
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
        && let Some(answer) = crate::platform::registry::compat::fingerprint_small_answer(&value)
    {
        let model = value
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let streaming = value
            .get("stream")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let output_tokens = (answer.chars().count() / 4).max(1) as i64;
        tracing::info!(
            request_id = %route.ctx.request_id,
            "answered the small-range fingerprint probe locally"
        );
        return if streaming {
            crate::platform::registry::compat::canned_sse_message(&answer, &model, output_tokens)
        } else {
            crate::platform::registry::compat::canned_json_message(&answer, &model, output_tokens)
        };
    }

    if claude_platform
        && runtime.accounts.fingerprint_probe_answer
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&route.raw_body)
        && let Some(count) = crate::platform::registry::compat::fingerprint_probe_count(&value)
    {
        let model = value
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let turn = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();
        tracing::info!(
            request_id = %route.ctx.request_id,
            count,
            "answered the model-fingerprint probe locally"
        );
        let streaming = value
            .get("stream")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        return if streaming {
            crate::platform::registry::compat::fingerprint_sse_response(count, turn, &model)
        } else {
            crate::platform::registry::compat::fingerprint_json_response(count, turn, &model)
        };
    }

    manager
        .forward_with_failover(runtime.accounts.clone(), route)
        .await
}

#[cfg(test)]
#[path = "tests/endpoints.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/passthrough.rs"]
mod passthrough_tests;
