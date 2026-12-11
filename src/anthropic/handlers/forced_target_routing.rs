use super::*;

/// Inspect protocol content only; strings and tool input JSON are not image blocks.
fn content_contains_image(content: &Value) -> bool {
    content.as_array().is_some_and(|blocks| {
        blocks
            .iter()
            .any(|block| match block.get("type").and_then(Value::as_str) {
                Some("image") => true,
                Some("tool_result") => block.get("content").is_some_and(content_contains_image),
                _ => false,
            })
    })
}

fn request_contains_image(payload: &MessagesRequest) -> bool {
    payload
        .messages
        .iter()
        .any(|message| content_contains_image(&message.content))
}

fn text_only(
    config: &crate::model::forced_model_mapping::ForcedModelMappingConfig,
    model: &str,
) -> bool {
    !config.image_routing.text_only_models.is_empty()
        && crate::model::model_support::model_is_supported_by_list(
            &config.image_routing.text_only_models,
            &[Some(model)],
        )
}

fn choose(
    state: &AppState,
    runtime: &RequestRuntimeConfig,
    endpoint: &str,
    payload: &MessagesRequest,
    budget: &InferenceAttemptBudget,
    extra_failed: Option<&str>,
) -> Option<(String, HashSet<u64>, bool)> {
    use crate::model::forced_model_mapping::{ForcedCredentialTarget, ForcedImageCandidate};
    let config = runtime.forced_model_mapping_for(endpoint)?;
    let base = super::super::forced_model::resolve_forced_target(&payload.model, config)?;
    let provider = state.kiro_provider.as_ref()?;
    let overrides = provider.forced_target_overrides();
    let resolve_model = |model: &str| {
        let resolution = state
            .model_capabilities
            .resolve_model_with_subscription_catalog(
                model,
                runtime.model_resolution_mode,
                &runtime.model_mapping,
                &runtime.subscription_model_lists,
            );
        // A configured candidate names one model; a missing version must not silently become
        // another version before account eligibility and candidate order are evaluated.
        if matches!(
            resolution.source,
            ModelResolutionSource::FamilyNormalized | ModelResolutionSource::Unsupported
        ) {
            None
        } else {
            resolution.upstream_model
        }
    };
    let image = config.image_routing.enabled && request_contains_image(payload);
    let candidates = if image {
        if config.image_routing.candidates.is_empty() {
            vec![ForcedImageCandidate {
                model: config.image_routing.target.clone(),
                require_explicit_support: false,
            }]
        } else {
            config.image_routing.candidates.clone()
        }
    } else {
        vec![ForcedImageCandidate {
            model: base.target_model.clone(),
            require_explicit_support: false,
        }]
    };
    let mut failed = budget
        .forced_dispatch
        .get()
        .map(|plan| plan.failed_models())
        .unwrap_or_default();
    if let Some(model) = extra_failed {
        failed.insert(model.to_string());
    }
    let excluded_ids = budget.empty_turn_credential_ids();
    let session_id = extract_stable_conversation_id(payload);
    for only_dispatchable in [true, false] {
        for (rank, candidate) in candidates.iter().enumerate() {
            if image && text_only(config, &candidate.model) {
                continue;
            }
            let targets = overrides
                .iter()
                .filter(|(id, _)| !excluded_ids.contains(id))
                .filter_map(|(id, account_target)| {
                    let ordinary = account_target.as_deref().unwrap_or(&base.target_model);
                    let keep_ordinary = !image
                        || (config.image_routing.only_when_unsupported
                            && !text_only(config, ordinary));
                    let target = if keep_ordinary {
                        ordinary
                    } else {
                        &candidate.model
                    };
                    let model = resolve_model(target)?;
                    Some((
                        *id,
                        ForcedCredentialTarget {
                            model,
                            rank: if keep_ordinary { 0 } else { rank },
                            require_explicit_support: !keep_ordinary
                                && candidate.require_explicit_support,
                        },
                    ))
                })
                .collect();
            if let Some((model, ids)) = provider.select_forced_target(
                &targets,
                &failed,
                endpoint,
                session_id.as_deref(),
                only_dispatchable,
            ) {
                return Some((model, ids, image));
            }
        }
    }
    None
}

pub(super) fn resolve(
    state: &AppState,
    runtime: &RequestRuntimeConfig,
    endpoint: &str,
    payload: &MessagesRequest,
    budget: &InferenceAttemptBudget,
) -> Option<super::super::forced_model::ForcedTarget> {
    let config = runtime.forced_model_mapping_for(endpoint)?;
    // 规则没命中时按客户端模型建立身份目标：改写模型与官方形态处理是两件事，
    // 不收敛的模型也要走思考语义 / 身份卡 / 知识注入这套处理。
    let mut forced =
        super::super::forced_model::resolve_forced_target(&payload.model, config).or_else(|| {
            super::super::forced_model::resolve_identity_target(&payload.model, config)
        })?;
    let has_account_targets = state.kiro_provider.as_ref().is_some_and(|provider| {
        provider
            .forced_target_overrides()
            .values()
            .any(Option::is_some)
    });
    if !has_account_targets && !config.image_routing.enabled {
        return Some(forced);
    }
    let plan = budget.forced_dispatch.get_or_init(Default::default);
    if let Some((model, ids, image)) = choose(state, runtime, endpoint, payload, budget, None) {
        tracing::info!(endpoint, target_model = %model, image_input = image, "selected account and forced target model");
        plan.has_alternatives.store(
            choose(state, runtime, endpoint, payload, budget, Some(&model)).is_some(),
            Ordering::Release,
        );
        plan.select(model.clone(), ids);
        forced.target_model = model;
        forced.routing_note = Some(
            if image {
                "image_input: selected configured image model"
            } else {
                "account_target: selected account model"
            }
            .to_string(),
        );
    } else {
        plan.select(forced.target_model.clone(), HashSet::new());
        forced.routing_note =
            Some("account_target: no eligible account and model combination".to_string());
    }
    Some(forced)
}

pub(super) fn validate_local_target(
    _state: &AppState,
    resolution: &ModelResolution,
) -> Option<Response> {
    (resolution.forced.as_ref()?.routing_note.as_deref()?
        == "account_target: no eligible account and model combination")
        .then(|| {
            envelope::error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                "No available account can serve the configured target model.",
            )
        })
}

pub(super) fn selected_resolution(
    state: &AppState,
    runtime: &RequestRuntimeConfig,
    budget: &InferenceAttemptBudget,
) -> Option<Result<ModelResolution, Response>> {
    let (model, _) = budget.forced_dispatch.get()?.selection()?;
    let resolution = state
        .model_capabilities
        .resolve_model_with_subscription_catalog(
            &model,
            runtime.model_resolution_mode,
            &Default::default(),
            &runtime.subscription_model_lists,
        );
    Some(
        if resolution.upstream_model.as_deref() == Some(model.as_str()) {
            Ok(resolution)
        } else {
            Err(envelope::error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                envelope::PUBLIC_MODEL_UNAVAILABLE_MESSAGE,
            ))
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn initialize_reroute(
    state: &AppState,
    headers: &HeaderMap,
    effective_raw_body: &Bytes,
    effective_probe: &Arc<RawMessagesBodyProbe>,
    raw_body: &Bytes,
    payload: &MessagesRequest,
    endpoint: &str,
    budget: &Arc<InferenceAttemptBudget>,
    request_api_key_id: &Option<String>,
    ingress_id: &Option<String>,
    requires_normalized_body: bool,
    attribution: &Option<RequestRejectionAttribution>,
    raw_preflight: &Option<RawExternalPreflightFailure>,
    runtime: &Arc<RequestRuntimeConfig>,
) {
    let Some(config) = runtime.forced_model_mapping_for(endpoint) else {
        return;
    };
    if !config.image_routing.enabled
        && state.kiro_provider.as_ref().is_none_or(|provider| {
            !provider
                .forced_target_overrides()
                .values()
                .any(Option::is_some)
        })
    {
        return;
    }
    let plan = budget.forced_dispatch.get_or_init(Default::default);
    let (
        state,
        headers,
        effective_raw_body,
        effective_probe,
        raw_body,
        payload,
        endpoint,
        request_api_key_id,
        ingress_id,
        attribution,
        raw_preflight,
        runtime,
    ) = (
        state.clone(),
        headers.clone(),
        effective_raw_body.clone(),
        effective_probe.clone(),
        raw_body.clone(),
        payload.clone(),
        endpoint.to_string(),
        request_api_key_id.clone(),
        ingress_id.clone(),
        attribution.clone(),
        raw_preflight.clone(),
        runtime.clone(),
    );
    plan.set_reroute(Arc::new(move |budget| {
        let (
            state,
            headers,
            effective_raw_body,
            effective_probe,
            raw_body,
            payload,
            endpoint,
            request_api_key_id,
            ingress_id,
            attribution,
            raw_preflight,
            runtime,
        ) = (
            state.clone(),
            headers.clone(),
            effective_raw_body.clone(),
            effective_probe.clone(),
            raw_body.clone(),
            payload.clone(),
            endpoint.clone(),
            request_api_key_id.clone(),
            ingress_id.clone(),
            attribution.clone(),
            raw_preflight.clone(),
            runtime.clone(),
        );
        Box::pin(async move {
            choose(&state, &runtime, &endpoint, &payload, &budget, None)?;
            // Poll the next prepared request on a fresh task stack instead of nesting a
            // second large handler inside the failing stream's poll chain.
            let task = tokio::spawn(async move {
                post_messages_inner(
                    state,
                    headers,
                    effective_raw_body,
                    effective_probe,
                    raw_body,
                    payload,
                    endpoint,
                    budget,
                    request_api_key_id,
                    ingress_id,
                    requires_normalized_body,
                    attribution,
                    raw_preflight,
                    Some(runtime),
                )
                .await
            });
            let _cancel = super::super::forced_dispatch::AbortOnDrop(task.abort_handle());
            task.await.ok()
        })
    }));
}

pub(super) async fn retry_provider_error(
    context: &RequestUsageContext,
    error: &anyhow::Error,
) -> Option<Response> {
    let attempts = KiroProvider::diagnostic_attempts_from_error(error);
    let retryable = attempts.last().is_some_and(|last| {
        last.status.is_none_or(|status| {
            status == 401 || status == 402 || status == 403 || status == 429 || status >= 500
        }) || last.error_type.as_deref().is_some_and(|kind| {
            matches!(
                kind,
                "model_unavailable_bad_request"
                    | "model_invalid_bad_request"
                    | "model_access_restricted"
            )
        })
    });
    if !retryable && local_scheduler_error_kind(error).is_none() {
        return None;
    }
    retry(context, attempts).await
}

pub(super) async fn retry(
    context: &RequestUsageContext,
    attempts: Vec<KiroCredentialAttempt>,
) -> Option<Response> {
    let budget = context.latency.inference_attempt_budget.clone();
    let plan = budget.forced_dispatch.get()?.clone();
    plan.retry(budget, attempts).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_current_history_and_tool_result_images_without_matching_tool_arguments() {
        for value in [
            json!([{"type":"image","source":{"type":"base64","data":"AA=="}}]),
            json!([{"type":"tool_result","tool_use_id":"t","content":[{"type":"image","source":{"type":"url","url":"https://example.invalid/x.png"}}]}]),
        ] {
            assert!(content_contains_image(&value));
        }
        for value in [
            json!("image"),
            json!([{"type":"text","text":"{\"type\":\"image\"}"}]),
            json!([{"type":"tool_use","input":{"type":"image"}}]),
            json!([{"type":"tool_result","content":"image"}]),
        ] {
            assert!(!content_contains_image(&value));
        }
    }
}
