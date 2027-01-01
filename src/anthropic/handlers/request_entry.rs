use super::*;

const MAX_ENTRY_ERROR_MESSAGE_CHARS: usize = 512;
static SCREENING_LOG_THROTTLE: std::sync::LazyLock<crate::common::log_throttle::LogThrottle> =
    std::sync::LazyLock::new(|| {
        crate::common::log_throttle::LogThrottle::new(std::time::Duration::from_secs(1))
    });

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_messages_endpoint(
    state: AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: String,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
    original_body: Option<Bytes>,
) -> Response {
    let runtime = state
        .kiro_provider
        .as_ref()
        .map(|provider| request_runtime_config(&state, provider))
        .unwrap_or_else(|| Arc::new(RequestRuntimeConfig::from_app_state(&state)));
    FROZEN_REQUEST_RUNTIME
        .scope(
            runtime,
            Box::pin(handle_messages_endpoint_scoped(
                state,
                headers,
                raw_body,
                endpoint,
                request_api_key_id,
                ingress_id,
                attribution,
                original_body,
            )),
        )
        .await
}

#[allow(clippy::too_many_arguments)]
async fn handle_messages_endpoint_scoped(
    state: AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: String,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
    original_body: Option<Bytes>,
) -> Response {
    let runtime = state
        .kiro_provider
        .as_ref()
        .map(|provider| request_runtime_config(&state, provider))
        .unwrap_or_else(|| Arc::new(RequestRuntimeConfig::from_app_state(&state)));
    let policy = &runtime.request_screening.session_protection;
    let trusted_internal_probe = request_api_key_id.as_deref().is_some_and(|request_key_id| {
        runtime.provider_config.as_ref().is_some_and(|config| {
            config.request_api_key_policies().iter().any(|key| {
                key.trusted_internal_probe
                    && crate::common::auth::request_api_key_id(&key.api_key) == request_key_id
            })
        })
    });
    let fee = policy.handling_fee.configured_positive().then(|| {
        let mut fee = super::super::handling_fee::HandlingFeeState::new(
            policy.handling_fee.clone(),
            policy.upstream_error_markers.clone(),
        );
        fee.set_trusted_internal_probe(trusted_internal_probe);
        Arc::new(fee)
    });
    let probe = fee.as_ref().map(|_| probe_raw_messages_body(&raw_body));
    let model = probe
        .as_ref()
        .and_then(|probe| probe.model.clone())
        .unwrap_or_default();
    let requested_stream = probe
        .as_ref()
        .and_then(|probe| probe.stream)
        .unwrap_or(false);
    let pricing = state.pricing_catalog.clone();
    let budget = Arc::new(InferenceAttemptBudget::with_auxiliary_max_attempts(
        runtime.inference_upstream_max_attempts,
        runtime.auxiliary_upstream_max_attempts,
    ));
    if let Some(config) = runtime.provider_config.clone() {
        budget.freeze_provider_config(config);
    }
    let attribution = attribution.map(|attribution| attribution.with_inference_budget(&budget));
    let mut transferred = false;
    let response = loop {
        let response = Box::pin(handle_messages_endpoint_inner(
            state.clone(),
            headers.clone(),
            raw_body.clone(),
            endpoint.clone(),
            request_api_key_id.clone(),
            ingress_id.clone(),
            attribution.clone(),
            original_body.clone(),
            fee.clone(),
            budget.clone(),
            runtime.clone(),
        ))
        .await;
        let control = response
            .extensions()
            .get::<super::super::pool_screening::PoolScreeningControl>()
            .cloned()
            .or_else(|| budget.pool_control());
        if let Some(control) = control
            && let Some(policy) = budget.pool_screening()
        {
            if !policy
                .public_committed
                .load(std::sync::atomic::Ordering::Acquire)
            {
                drop(response);
                if !transferred && control.to.is_some() {
                    // Drop the old body/lease before entering the target queue.
                    policy.mark_handoff_handled();
                    budget.begin_risk_handoff_usage();
                    transferred = true;
                    continue;
                }
                if !budget.has_final_usage()
                    && let Ok(payload) = serde_json::from_slice::<MessagesRequest>(&raw_body)
                {
                    let input = token::count_all_tokens(
                        &payload.model,
                        payload.system.as_deref(),
                        &payload.messages,
                        payload.tools.as_deref(),
                    ) as i32;
                    let context = prepare_usage_context_with_inference_attempt_budget(
                        &state,
                        runtime.cache_policy_for_path(&endpoint),
                        &endpoint,
                        payload.stream,
                        &payload,
                        None,
                        None,
                        None,
                        input,
                        budget.clone(),
                        request_api_key_id.clone(),
                        None,
                        false,
                        false,
                    );
                    context
                        .attach_credential(None, None, false, false, Vec::new())
                        .record_failure_with_public_error(
                            UsageRecordStatus::Error,
                            control.public_type(),
                            control.public_risk().detail(),
                            Some(UsagePublicError {
                                status_code: control.public_status().as_u16(),
                                error_type: control.public_type().into(),
                                message: control.public_risk().message,
                            }),
                        );
                }
                break control.response(budget.request_id());
            }
        }
        break response;
    };
    let response = if !response.status().is_success()
        && budget.needs_pre_usage_terminal_projection()
    {
        let (mut parts, body) = response.into_parts();
        let bytes = match axum::body::to_bytes(body, usize::MAX).await {
            Ok(bytes) => bytes,
            Err(_) => {
                parts.status = StatusCode::BAD_GATEWAY;
                Bytes::from(serde_json::to_vec(&json!({"type":"error", "request_id":budget.request_id(), "error":{"type":"api_error", "message":envelope::PUBLIC_PROCESSING_FAILED_MESSAGE}})).unwrap())
            }
        };
        let mut value = serde_json::from_slice::<Value>(&bytes).ok();
        budget.project_pre_usage_terminal(
            parts.status.as_u16(),
            value.as_ref().and_then(|v| v["error"]["type"].as_str()),
            value.as_ref().and_then(|v| v["error"]["message"].as_str()),
            &pricing,
        );
        parts.headers.remove("request-id");
        parts.headers.remove("anthropic-request-id");
        envelope::insert_request_id_headers(&mut parts.headers, budget.request_id());
        let bytes = if let Some(value) = value.as_mut() {
            if value.get("request_id").is_some() {
                value["request_id"] = json!(budget.request_id());
            }
            Bytes::from(serde_json::to_vec(value).unwrap_or_else(|_| bytes.to_vec()))
        } else {
            bytes
        };
        parts.headers.remove(header::CONTENT_LENGTH);
        Response::from_parts(parts, Body::from(bytes))
    } else {
        response
    };
    let stream_body_owns_result = response.status().is_success()
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
    budget.finish_deferred_usage(stream_body_owns_result);
    match fee {
        Some(fee) => {
            super::super::handling_fee_delivery::deliver(
                response,
                fee,
                pricing,
                model,
                requested_stream,
            )
            .await
        }
        None => response,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_messages_endpoint_inner(
    state: AppState,
    headers: HeaderMap,
    mut raw_body: Bytes,
    endpoint: String,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
    original_body: Option<Bytes>,
    handling_fee: Option<Arc<super::super::handling_fee::HandlingFeeState>>,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    runtime_config: Arc<RequestRuntimeConfig>,
) -> Response {
    let original_body = original_body.unwrap_or_else(|| raw_body.clone());
    inference_attempt_budget.set_dispatch_route(&endpoint);
    inference_attempt_budget
        .set_first_output_deadline_after(runtime_config.inference_first_output_timeout_secs);
    if let Some(fee) = handling_fee {
        inference_attempt_budget.set_handling_fee(fee);
    }
    let local_dispatch_max_wait_secs = state
        .kiro_provider
        .as_ref()
        .map(|provider| {
            provider
                .runtime_config_snapshot()
                .credential_dispatch_max_wait_secs
        })
        .unwrap_or(5);
    let shared_dispatch_max_wait_secs = local_dispatch_max_wait_secs
        .max(
            runtime_config
                .external_pools
                .effective_dispatch_max_wait_secs(),
        )
        .max(
            runtime_config
                .external_pools
                .external_pool_local_rescue_max_wait_secs,
        );
    inference_attempt_budget.set_dispatch_deadline_after(std::time::Duration::from_secs(
        shared_dispatch_max_wait_secs.max(1),
    ));
    let mut defaulted_max_tokens = None;
    // `between_tools` is aliased to adaptive below; a forced mapping needs the original value.
    let between_tools_requested = raw_thinking_type_is(&raw_body, "between_tools");
    let mut raw_probe = probe_raw_messages_body(&raw_body);
    if let Err(error) = apply_missing_max_tokens_policy_with_probe(
        &mut raw_body,
        &raw_probe,
        runtime_config.missing_max_tokens,
        &mut defaulted_max_tokens,
    ) {
        let request_id = envelope::request_id();
        record_entry_request_error(
            attribution.as_ref(),
            &endpoint,
            &request_id,
            &error,
            Some(&raw_probe),
        );
        return error.to_response(&request_id);
    }
    if defaulted_max_tokens.is_some() {
        raw_probe = probe_raw_messages_body(&raw_body);
    }
    if let Some(response) = forced_cache_prewarm_response(&raw_probe, &runtime_config, &endpoint) {
        return response;
    }
    if let Some(probe_error) = raw_probe.scan_error() {
        let request_id = envelope::request_id();
        let error = entry_error_from_raw_probe(probe_error);
        record_entry_request_error(
            attribution.as_ref(),
            &endpoint,
            &request_id,
            &error,
            Some(&raw_probe),
        );
        return error.to_response(&request_id);
    }
    let downstream_group = super::super::screening_identity::downstream_group(&headers);
    let explicit_global = runtime_config.request_screening.global_policy.is_some();
    if explicit_global && inference_attempt_budget.pool_screening().is_none() {
        let external = &runtime_config.external_pools;
        let strict_external = external.external_pools_enabled
            && external.external_direct_policy_enabled
            && external.external_pool_route_allowed(&endpoint);
        inference_attempt_budget.set_pool_screening(
            super::super::pool_screening::RequestPoolScreening::new_with_group(
                runtime_config.request_screening.clone(),
                raw_body.clone(),
                runtime_config.reasoning_extraction_guard,
                endpoint.clone(),
                request_api_key_id.clone(),
                inference_attempt_budget.request_id().to_string(),
                external.local_pool_route_allowed(&endpoint) && !strict_external,
                external.external_pools_enabled && external.external_pool_route_allowed(&endpoint),
                downstream_group,
            ),
        );
    }
    let global_active = runtime_config
        .request_screening
        .global_policy
        .is_none_or(|p| p.enabled && (p.local_pool_enabled || p.external_pool_enabled));
    let screening_pool = state
        .kiro_provider
        .as_ref()
        .and_then(|p| p.screening_pool());
    let legacy_storage_required = !explicit_global
        && (runtime_config.request_screening.session_protection.enabled
            || runtime_config
                .request_screening
                .session_protection
                .handling_fee
                .configured_positive());
    let collect_evidence =
        global_active && (explicit_global || runtime_config.request_screening.enabled());
    let session_protection = if let Some(existing) = inference_attempt_budget.protection() {
        Some(existing.clone())
    } else if legacy_storage_required || (collect_evidence && screening_pool.is_some()) {
        let Some(pool) = screening_pool else {
            return envelope::error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                "Session protection storage unavailable; request was not sent upstream.",
            );
        };
        let key_name = state.kiro_provider.as_ref().and_then(|provider| {
            let config = provider.runtime_config_snapshot();
            config
                .request_api_keys()
                .iter()
                .enumerate()
                .find_map(|(index, key)| {
                    (Some(crate::common::auth::request_api_key_id(key)) == request_api_key_id).then(
                        || {
                            config
                                .request_api_key_policies
                                .iter()
                                .find(|p| p.api_key == *key)
                                .map(|p| p.name.clone())
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| format!("请求 Key {}", index + 1))
                        },
                    )
                })
        });
        let context = match super::super::session_protection::ProtectionContext::new(
            pool,
            runtime_config.request_screening.session_protection.clone(),
            &headers,
            original_body,
            &raw_body,
            endpoint.clone(),
            request_api_key_id.clone(),
            key_name,
            ingress_id.clone(),
            runtime_config.screening_rules_hash(),
            &raw_probe,
        ) {
            Ok(context) => context,
            Err(message) => {
                return envelope::error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    message,
                );
            }
        };
        if !explicit_global {
            match context.existing_block().await {
                Ok(Some(incident)) => {
                    let risk = super::super::risk_error::RiskError::blocked_session()
                        .with_non_retryable_request(
                            runtime_config
                                .request_screening
                                .session_protection
                                .non_retryable_upstream_refusal,
                        );
                    let response = risk.response(StatusCode::FORBIDDEN, &envelope::request_id());
                    let mut usage_context =
                        request_rejection_usage_context_from_probe(&raw_probe).unwrap_or_default();
                    usage_context.conversation_id = context.conversation_id().cloned();
                    let metadata = json!({
                        "riskError":risk,
                        "requestScreening":{"action":"block","sessionBlocked":true,"incidentId":incident}
                    });
                    if let Err(error) = context
                        .record(
                            inference_attempt_budget.request_id(),
                            None,
                            "existing_session_hold",
                            metadata.clone(),
                            false,
                        )
                        .await
                    {
                        tracing::error!(%error, "failed to record held session follow-up");
                    }
                    if let Some(fee) = inference_attempt_budget.handling_fee() {
                        fee.charge_screening(
                            "existing_session_hold",
                            &risk,
                            &state.pricing_catalog,
                            usage_context.model.as_deref().unwrap_or_default(),
                            0,
                        );
                    }
                    record_pre_usage_rejection_with_metadata_and_context(
                        attribution.as_ref(),
                        RequestRejectionReason::RequestScreeningBlocked,
                        &endpoint,
                        &response,
                        Some(metadata),
                        Some(usage_context),
                    );
                    return response;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(%error,"session protection lookup failed; no upstream dispatch");
                    return envelope::error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "api_error",
                        "Session protection storage unavailable; request was not sent upstream.",
                    );
                }
            }
        }
        inference_attempt_budget.set_protection(context.clone());
        Some(context)
    } else {
        None
    };
    let mut screening_hits = if explicit_global
        || !runtime_config.request_screening.local_rules_enabled
    {
        Vec::new()
    } else {
        match super::super::request_screening::inspect_scoped(
            &raw_body,
            &runtime_config.request_screening,
            &endpoint,
            request_api_key_id.as_deref(),
            session_protection
                .as_ref()
                .and_then(|p| p.downstream_user()),
            downstream_group,
            false,
        ) {
            Ok(hits) => hits,
            Err(error) => {
                tracing::error!(
                    endpoint,
                    error,
                    "request screening configuration or request is invalid"
                );
                let response = envelope::error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "Request screening could not evaluate this request.",
                );
                record_pre_usage_rejection_with_metadata_and_context(
                    attribution.as_ref(),
                    RequestRejectionReason::RequestScreeningBlocked,
                    &endpoint,
                    &response,
                    Some(
                        json!({"requestScreening":{"action":"block","evaluationFailed":true,"matchedRules":0,"hits":[]}}),
                    ),
                    request_rejection_usage_context_from_probe(&raw_probe),
                );
                return response;
            }
        }
    };
    let reasoning_guard_clause = if explicit_global {
        None
    } else {
        super::super::reasoning_guard::matched_clause(
            &raw_body,
            runtime_config.reasoning_extraction_guard,
        )
    };
    let reasoning_guard_blocked = reasoning_guard_clause.is_some();
    if let Some(clause) = reasoning_guard_clause {
        screening_hits.push(super::super::request_screening::reasoning_guard_hit(
            &clause,
        ));
    }
    let screening_metadata = (!screening_hits.is_empty())
        .then(|| super::super::request_screening::audit_metadata(&screening_hits));
    if let Some(metadata) = &screening_metadata {
        inference_attempt_budget.set_screening_metadata(metadata.clone());
        if let Some(attribution) = &attribution {
            attribution.set_screening_metadata(metadata.clone());
        }
    }
    let screening_external_only = screening_hits
        .iter()
        .any(|hit| hit.action == crate::model::request_screening::ScreeningAction::ExternalOnly);
    if screening_external_only {
        inference_attempt_budget.restrict_to_external();
    }
    if !screening_hits.is_empty() {
        let blocked = screening_hits
            .iter()
            .any(|hit| hit.action == crate::model::request_screening::ScreeningAction::Block);
        if let Some(suppressed) = SCREENING_LOG_THROTTLE.admit() {
            tracing::info!(endpoint, ingress_id = ?ingress_id, matched_rules = screening_hits.len(), blocked, external_only = screening_external_only, suppressed_since_last = suppressed, "request screening matched");
        }
        if blocked {
            let risk = super::super::risk_error::RiskError::local_rules(
                &screening_hits,
                reasoning_guard_blocked,
            )
            .with_non_retryable_local_interception(
                runtime_config
                    .request_screening
                    .session_protection
                    .non_retryable_local_interception,
            );
            let response = risk.response(StatusCode::FORBIDDEN, &envelope::request_id());
            let mut protection_metadata = json!({});
            if let Some(protection) = &session_protection {
                let request = response
                    .headers()
                    .get("request-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("missing-request-id");
                match protection
                    .record(
                        request,
                        None,
                        "local_rule",
                        json!({"riskError":risk,"requestScreening":screening_metadata}),
                        protection.config.enabled && protection.config.block_on_local_rule,
                    )
                    .await
                {
                    Ok(id) => {
                        protection_metadata =
                            json!({"incidentId":id,"sessionId":protection.session_id})
                    }
                    Err(error) => {
                        tracing::error!(%error,"local block persisted ledger write failed; request remains blocked");
                        protection_metadata = json!({"persistenceFailed":true});
                    }
                }
            }
            let mut usage_context =
                request_rejection_usage_context_from_probe(&raw_probe).unwrap_or_default();
            usage_context.conversation_id = session_protection
                .as_ref()
                .and_then(|p| p.session_id.clone());
            if let Some(fee) = inference_attempt_budget.handling_fee() {
                fee.charge_screening(
                    "local_rule",
                    &risk,
                    &state.pricing_catalog,
                    usage_context.model.as_deref().unwrap_or_default(),
                    0,
                );
            }
            record_pre_usage_rejection_with_metadata_and_context(
                attribution.as_ref(),
                if reasoning_guard_blocked {
                    RequestRejectionReason::ReasoningExtractionBlocked
                } else {
                    RequestRejectionReason::RequestScreeningBlocked
                },
                &endpoint,
                &response,
                Some(
                    json!({"riskError":risk,"requestScreening":screening_metadata,"sessionProtection":protection_metadata,"reasoningExtractionGuard":reasoning_guard_blocked.then_some(json!({"mode":runtime_config.reasoning_extraction_guard.mode}))}),
                ),
                Some(usage_context),
            );
            return response;
        }
        if let Some(protection) = &session_protection
            && let Err(error) = protection
                .record(
                    inference_attempt_budget.request_id(),
                    None,
                    "request_screening_observe",
                    json!({"requestScreening":screening_metadata}),
                    false,
                )
                .await
        {
            tracing::error!(%error, "failed to persist legacy screening evidence");
        }
    }
    let thinking_policy_input = raw_body.clone();
    let mut requires_normalized_body = false;
    let runtime_config = {
        let mut config = runtime_config.as_ref().clone();
        if let Some(forced) = config.forced_model_mapping_for(&endpoint).cloned() {
            config.thinking_policy = config.thinking_policy.with_legacy_forced_defaults(&forced);
        }
        Arc::new(config)
    };
    let mut compat = runtime_config.local_request_compat;
    let policy_model = raw_probe.model.clone().unwrap_or_default();
    if runtime_config
        .thinking_policy
        .preserves_computation(&endpoint, &policy_model)
    {
        compat.thinking_type_aliases = false;
        // Preserve the client's computation intent, while independently honoring the
        // explicit effort compatibility switches. Those switches only repair invalid
        // spellings/values; canonical effort and omitted effort are never rewritten.
    }
    // Preserving a valid client budget does not opt out of the independent
    // compatibility switch. The budget normalizer leaves valid controls intact;
    // custom defaults and forced computation still take priority below.
    match normalize_raw_client_reasoning_aliases_with_switches(&raw_body, &raw_probe, &compat) {
        Ok(Some(rewrite)) => {
            let (effort_action, original_effort) = match &rewrite.effort {
                None => (None, None),
                Some(EffortRewrite::DroppedNone) => (Some("dropped_none"), None),
                Some(EffortRewrite::Normalized { original, .. }) => {
                    (Some("normalized_case"), Some(original.as_str()))
                }
                Some(EffortRewrite::DroppedUnknown { original }) => {
                    (Some("dropped_unknown"), Some(original.as_str()))
                }
            };
            tracing::info!(
                endpoint,
                model = ?raw_probe.model,
                effort_action,
                original_effort,
                thinking_type_alias = ?rewrite.thinking_type,
                "normalized client reasoning aliases before routing"
            );
            raw_body = rewrite.body;
            raw_probe = probe_raw_messages_body(&raw_body);
            requires_normalized_body = true;
        }
        Ok(None) => {}
        Err(message) => {
            let request_id = envelope::request_id();
            let error = EntryRequestError::invalid(message, "reasoning_alias_normalization_failed");
            record_entry_request_error(
                attribution.as_ref(),
                &endpoint,
                &request_id,
                &error,
                Some(&raw_probe),
            );
            return error.to_response(&request_id);
        }
    }
    let model_max_output_tokens = raw_probe
        .model
        .as_deref()
        .filter(|_| compat.repair_thinking_budget)
        .and_then(|model| {
            let resolution = state.model_capabilities.resolve_model_with_mapping(
                model,
                runtime_config.model_resolution_mode,
                &runtime_config.model_mapping,
            );
            resolution
                .upstream_model
                .as_deref()
                .and_then(|resolved| state.model_capabilities.max_output_tokens_for(resolved))
                .or_else(|| state.model_capabilities.max_output_tokens_for(model))
        });
    let (thinking_defaults, thinking_overrides) = runtime_config
        .thinking_policy
        .effective(&endpoint, &policy_model);
    if thinking_overrides.mode != crate::model::thinking_policy::ThinkingMode::FollowUser {
        match super::super::thinking_policy::apply_raw(
            &raw_body,
            &runtime_config.thinking_policy,
            &endpoint,
            &policy_model,
        ) {
            Ok(Some(body)) => {
                raw_body = body;
                raw_probe = probe_raw_messages_body(&raw_body);
                requires_normalized_body = true;
            }
            Ok(None) => {}
            Err(message) => {
                let request_id = envelope::request_id();
                let error = EntryRequestError::invalid(message, "thinking_policy_invalid");
                record_entry_request_error(
                    attribution.as_ref(),
                    &endpoint,
                    &request_id,
                    &error,
                    Some(&raw_probe),
                );
                return error.to_response(&request_id);
            }
        }
    }
    let configured_budget = matches!(
        thinking_defaults.budget_tokens,
        crate::model::thinking_policy::ThinkingBudgetDefault::Tokens(_)
    );
    let budget_repair = if compat.repair_thinking_budget && !configured_budget {
        normalize_raw_reasoning_protocol_with_probe_and_limit(
            &raw_body,
            &raw_probe,
            model_max_output_tokens,
        )
    } else {
        Ok(None)
    };
    match budget_repair {
        Ok(Some(normalization)) => {
            tracing::info!(
                endpoint,
                model = ?raw_probe.model,
                model_max_output_tokens,
                thinking_type = normalization.thinking_type,
                original_max_tokens = ?normalization.original_max_tokens,
                normalized_max_tokens = ?normalization.normalized_max_tokens,
                original_budget_tokens = ?normalization.original_budget_tokens,
                normalized_budget_tokens = ?normalization.normalized_budget_tokens,
                normalization_reason = %normalization.normalization_reason,
                "normalized recoverable thinking token controls before routing"
            );
            raw_body = normalization.body;
            raw_probe = probe_raw_messages_body(&raw_body);
            requires_normalized_body = true;
        }
        Ok(None) => {}
        Err(message) => {
            let request_id = envelope::request_id();
            let error = EntryRequestError::invalid(message, "reasoning_normalization_failed");
            record_entry_request_error(
                attribution.as_ref(),
                &endpoint,
                &request_id,
                &error,
                Some(&raw_probe),
            );
            return error.to_response(&request_id);
        }
    }

    match super::super::thinking_policy::apply_raw(
        &raw_body,
        &runtime_config.thinking_policy,
        &endpoint,
        raw_probe.model.as_deref().unwrap_or(""),
    ) {
        Ok(Some(body)) => {
            raw_body = body;
            raw_probe = probe_raw_messages_body(&raw_body);
            requires_normalized_body = true;
        }
        Ok(None) => {}
        Err(message) => {
            let id = envelope::request_id();
            let error = EntryRequestError::invalid(message, "thinking_policy_invalid");
            record_entry_request_error(
                attribution.as_ref(),
                &endpoint,
                &id,
                &error,
                Some(&raw_probe),
            );
            return error.to_response(&id);
        }
    }
    inference_attempt_budget.set_thinking_policy_metadata(
        super::super::thinking_policy::diagnostics(
            &runtime_config.thinking_policy,
            &endpoint,
            raw_probe.model.as_deref().unwrap_or(""),
            &thinking_policy_input,
            &raw_body,
        ),
    );
    // Raw external routes preserve the request after missing-max-token and
    // recoverable-thinking normalization. Requests that needed any rewrite
    // bypass raw passthrough so all routes use the same parsed body.
    let effective_raw_body = raw_body.clone();

    let reasoning_validation = if allows_forced_native_between_tools(
        &runtime_config,
        &endpoint,
        &policy_model,
    ) {
        super::super::request_facts::validate_raw_reasoning_protocol_with_probe_and_native_between_tools(
            &effective_raw_body, &raw_probe, true,
        )
    } else {
        validate_raw_reasoning_protocol_with_probe(&effective_raw_body, &raw_probe)
    };
    if let Err(message) = reasoning_validation {
        let request_id = envelope::request_id();
        let original_effort = message
            .starts_with("output_config.effort")
            .then(|| {
                super::super::request_facts::raw_output_effort_for_record(
                    &effective_raw_body,
                    &raw_probe,
                )
            })
            .flatten();
        let error = EntryRequestError::invalid(message, "invalid_reasoning_protocol")
            .with_original_effort(original_effort);
        record_entry_request_error(
            attribution.as_ref(),
            &endpoint,
            &request_id,
            &error,
            Some(&raw_probe),
        );
        return error.to_response(&request_id);
    }

    let effective_raw_body = raw_body.clone();

    let raw_history_sanitization =
        super::super::transcript_sanitizer::sanitize_raw_request_assistant_history_with_probe(
            &raw_body, &raw_probe,
        );
    let raw_history_sanitization = match raw_history_sanitization {
        Ok(sanitization) => sanitization,
        Err(error) => {
            let request_id = envelope::request_id();
            let error = EntryRequestError::invalid(
                format!("Invalid JSON body: {error}"),
                "request_history_inspection_failed",
            );
            record_entry_request_error(
                attribution.as_ref(),
                &endpoint,
                &request_id,
                &error,
                Some(&raw_probe),
            );
            return error.to_response(&request_id);
        }
    };
    if raw_history_sanitization.requires_normalized_body {
        requires_normalized_body = true;
    }
    let effective_raw_probe = Arc::new(raw_probe);
    let mut parsed_raw_probe = effective_raw_probe.clone();
    if let Some((sanitized_body, report)) = raw_history_sanitization.sanitized_body {
        if runtime_config.compat_profile.is_strict() && report.blocks > 0 {
            let request_id = envelope::request_id();
            let error = EntryRequestError::invalid(
                envelope::PUBLIC_INVALID_REQUEST_MESSAGE,
                "strict_request_protocol_contamination",
            );
            record_entry_request_error(
                attribution.as_ref(),
                &endpoint,
                &request_id,
                &error,
                Some(&effective_raw_probe),
            );
            return envelope::error_response_with_id_and_headers(
                error.status,
                error.error_type,
                envelope::public_message_with_error_id(&error.message, &request_id),
                &request_id,
                [("x-error-id", request_id.clone())],
            );
        }
        raw_body = Bytes::from(sanitized_body);
        parsed_raw_probe = Arc::new(probe_raw_messages_body(&raw_body));
        requires_normalized_body = true;
    }

    if screening_external_only {
        return Box::pin(screening_external_only_response(
            &state,
            &runtime_config,
            headers,
            effective_raw_body,
            effective_raw_probe,
            &endpoint,
            inference_attempt_budget,
            request_api_key_id,
            ingress_id,
            attribution.as_ref(),
        ))
        .await;
    }
    if should_try_raw_external_routes(requires_normalized_body)
        && inference_attempt_budget.permits_pool(super::super::pool_screening::PoolSide::External)
    {
        if let Some(response) = maybe_raw_external_direct_response(
            &state,
            headers.clone(),
            effective_raw_body.clone(),
            &endpoint,
            inference_attempt_budget.clone(),
            request_api_key_id.clone(),
            ingress_id.clone(),
            effective_raw_probe.clone(),
        )
        .await
        {
            return response;
        }
        let mut raw_preflight_failure = None;
        if let Some(decision) = maybe_raw_external_preflight_response(
            &state,
            headers.clone(),
            effective_raw_body.clone(),
            &endpoint,
            inference_attempt_budget.clone(),
            request_api_key_id.clone(),
            ingress_id.clone(),
            effective_raw_probe.clone(),
        )
        .await
        {
            match decision {
                RawExternalPreflightDecision::Response(response) => return response,
                RawExternalPreflightDecision::ContinueWithLocalRescue(failure) => {
                    raw_preflight_failure = Some(failure);
                }
            }
        }
        return Box::pin(continue_messages_endpoint_after_raw_external_routes(
            state,
            headers,
            effective_raw_body,
            effective_raw_probe,
            raw_body,
            parsed_raw_probe,
            endpoint,
            inference_attempt_budget,
            request_api_key_id,
            ingress_id,
            requires_normalized_body,
            attribution,
            raw_preflight_failure,
            between_tools_requested,
        ))
        .await;
    }
    Box::pin(continue_messages_endpoint_after_raw_external_routes(
        state,
        headers,
        effective_raw_body,
        effective_raw_probe,
        raw_body,
        parsed_raw_probe,
        endpoint,
        inference_attempt_budget,
        request_api_key_id,
        ingress_id,
        requires_normalized_body,
        attribution,
        None,
        between_tools_requested,
    ))
    .await
}

#[allow(clippy::too_many_arguments)]
async fn screening_external_only_response(
    state: &AppState,
    runtime: &RequestRuntimeConfig,
    headers: HeaderMap,
    body: Bytes,
    probe: Arc<RawMessagesBodyProbe>,
    endpoint: &str,
    budget: Arc<InferenceAttemptBudget>,
    key: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<&RequestRejectionAttribution>,
) -> Response {
    if external_pool_enabled_for_endpoint(&runtime.external_pools, endpoint)
        && let Some(manager) = &state.external_pool_manager
        && manager
            .has_eligible_pool_for_route_and_model(
                &runtime.external_pools,
                endpoint,
                probe.model.as_deref().unwrap_or(""),
                probe.model.as_deref(),
            )
            .await
    {
        let route = raw_external_route_request_with_hints(
            state,
            runtime,
            &runtime.cache_policy_for_path(endpoint),
            headers,
            body.clone(),
            endpoint,
            budget.request_id().to_string(),
            UsageRouteSubtype::ExternalDirectPolicy,
            None,
            Some("request_screening_external_only".into()),
            None,
            budget,
            key,
            ingress_id,
            probe,
        );
        let route = prepare_screening_external_only_route(route);
        return manager
            .forward_with_failover(runtime.external_pools.clone(), route)
            .await;
    }
    let response = envelope::error_response(
        StatusCode::FORBIDDEN,
        "permission_error",
        "Request screening requires an available external pool; local fallback is prohibited.",
    );
    record_pre_usage_rejection_with_metadata_and_context(
        attribution,
        RequestRejectionReason::RequestScreeningBlocked,
        endpoint,
        &response,
        budget.merge_screening_metadata(Some(json!({"screeningExternalPoolUnavailable":true}))),
        request_rejection_usage_context_from_probe(&probe),
    );
    response
}

fn prepare_screening_external_only_route(mut route: ExternalRouteRequest) -> ExternalRouteRequest {
    route.body_mode_filter = None;
    // Both raw and normalized pools retain the native client controls; this
    // branch never enters local materialization or rescue.
    route.payload = serde_json::from_slice(&route.raw_body).ok();
    route
}

#[allow(clippy::too_many_arguments)]
async fn continue_messages_endpoint_after_raw_external_routes(
    state: AppState,
    headers: HeaderMap,
    effective_raw_body: Bytes,
    effective_raw_probe: Arc<RawMessagesBodyProbe>,
    raw_body: Bytes,
    parsed_raw_probe: Arc<RawMessagesBodyProbe>,
    endpoint: String,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    requires_normalized_body: bool,
    attribution: Option<RequestRejectionAttribution>,
    raw_preflight_failure: Option<RawExternalPreflightFailure>,
    between_tools_requested: bool,
) -> Response {
    let runtime_config = state
        .kiro_provider
        .as_ref()
        .map(|provider| request_runtime_config(&state, provider))
        .unwrap_or_else(|| Arc::new(RequestRuntimeConfig::from_app_state(&state)));
    if let Some(response) = maybe_local_pool_unavailable_fast_fail_response(
        &state,
        &runtime_config,
        &endpoint,
        attribution.as_ref(),
        &parsed_raw_probe,
    ) {
        return response;
    }
    let request_id = envelope::request_id();
    // Forced model mapping keeps mid-conversation system messages in place (see
    // `normalize_message_roles`); decide it from the requested model before parsing.
    let keep_system_position = parsed_raw_probe.model.as_deref().is_some_and(|model| {
        runtime_config
            .forced_model_mapping_for(&endpoint)
            .and_then(|config| super::super::forced_model::resolve_forced_target(model, config))
            .is_some()
    });
    let allow_native_between_tools = allows_forced_native_between_tools(
        &runtime_config,
        &endpoint,
        parsed_raw_probe.model.as_deref().unwrap_or(""),
    );
    let payload = match parse_messages_payload_with_probe_and_roles(
        &raw_body,
        &parsed_raw_probe,
        &request_id,
        &runtime_config.local_request_compat,
        keep_system_position,
        allow_native_between_tools,
    ) {
        Ok(mut payload) => {
            strip_system_reminder_blocks(
                &mut payload,
                runtime_config.strip_system_reminders_enabled,
            );
            if keep_system_position {
                super::super::forced_model::apply_mid_conversation_controls(
                    &raw_body,
                    &mut payload,
                );
                super::super::forced_model::apply_deferred_tool_loading(&raw_body, &mut payload);
                super::super::forced_model::apply_tool_input_examples(&raw_body, &mut payload);
                restore_forced_between_tools_alias(
                    &mut payload,
                    between_tools_requested,
                    &runtime_config.thinking_policy,
                    &endpoint,
                );
            }
            payload
        }
        Err(error) => {
            record_entry_request_error(
                attribution.as_ref(),
                &endpoint,
                &request_id,
                &error,
                Some(&parsed_raw_probe),
            );
            return error.to_response(&request_id);
        }
    };
    // Keep the same forced-route authorization through local conversion. A
    // concurrent settings change must not turn an accepted native control into
    // an ordinary local request with different reasoning semantics.
    let runtime_override = (allow_native_between_tools
        && payload
            .thinking
            .as_ref()
            .is_some_and(|thinking| thinking.thinking_type == "between_tools"))
    .then_some(runtime_config);
    Box::pin(post_messages_inner(
        state,
        headers,
        effective_raw_body,
        effective_raw_probe,
        raw_body,
        payload,
        endpoint,
        inference_attempt_budget,
        request_api_key_id,
        ingress_id,
        requires_normalized_body,
        attribution,
        raw_preflight_failure,
        runtime_override,
    ))
    .await
}

static EARLY_REJECTION_LOG_THROTTLE: std::sync::LazyLock<crate::common::log_throttle::LogThrottle> =
    std::sync::LazyLock::new(|| {
        crate::common::log_throttle::LogThrottle::new(std::time::Duration::from_secs(1))
    });

fn should_try_raw_external_routes(requires_normalized_body: bool) -> bool {
    !requires_normalized_body
}

fn maybe_local_pool_unavailable_fast_fail_response(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    endpoint: &str,
    attribution: Option<&RequestRejectionAttribution>,
    raw_probe: &RawMessagesBodyProbe,
) -> Option<Response> {
    let provider = state.kiro_provider.as_ref()?;
    if runtime_config.forced_model_mapping_for(endpoint).is_some()
        && provider
            .forced_target_overrides()
            .values()
            .any(Option::is_some)
    {
        return None;
    }
    // The target depends on content not yet parsed/materialized. The normal dispatch gate
    // remains authoritative once the image model has been selected.
    if runtime_config
        .forced_model_mapping_for(endpoint)
        .is_some_and(|config| config.image_routing.enabled)
    {
        return None;
    }
    let model = raw_probe
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())?;

    // The dispatch queue is full and no credential has a free slot: the scheduler would turn
    // this request away anyway, so answer before parsing the body. During an overload this is
    // the bulk of incoming requests, and the cheaper the rejection the faster the queued ones
    // drain.
    let external_can_take_route = runtime_config.external_pools.external_pools_enabled
        && state.external_pool_manager.as_ref().is_some_and(|manager| {
            manager.has_cached_eligible_pool_for_route_and_model(
                &runtime_config.external_pools,
                endpoint,
                model,
                None,
            )
        });
    // A forced model mapping dispatches the local request under its target model.
    let dispatch_model = runtime_config
        .forced_model_mapping_for(endpoint)
        .and_then(|config| super::super::forced_model::resolve_forced_target(model, config))
        .map(|forced| forced.target_model);
    let dispatch_model = dispatch_model.as_deref().unwrap_or(model);
    if !external_can_take_route
        && runtime_config
            .external_pools
            .local_pool_route_allowed(endpoint)
        && let Some(retry_after_secs) =
            provider.dispatch_queue_full_retry_after(dispatch_model, endpoint)
    {
        if let Some(attribution) = attribution {
            attribution.apply_local_temporary_backoff(retry_after_secs);
        }
        let request_id = envelope::request_id();
        // Every arriving request takes this path while the queue is full: log one line a second.
        if let Some(suppressed) = EARLY_REJECTION_LOG_THROTTLE.admit() {
            tracing::warn!(
                request_id,
                endpoint,
                model,
                retry_after_secs,
                suppressed_since_last = suppressed,
                "local dispatch queue is full and no credential has a free slot; rejecting before body processing"
            );
        }
        let response = envelope::error_response_with_id_and_headers(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            envelope::public_rate_limit_message(Some(retry_after_secs)),
            &request_id,
            [("retry-after", retry_after_secs.to_string())],
        );
        record_pre_usage_rejection_with_metadata_and_context(
            attribution,
            RequestRejectionReason::LocalPoolTemporaryUnavailable,
            endpoint,
            &response,
            Some(serde_json::json!({ "localState": "dispatch_queue_full" })),
            request_rejection_usage_context_from_probe(raw_probe),
        );
        return Some(response);
    }

    // If external pools are globally enabled and wired, the normalized external fallback path may
    // still be eligible after typed parsing. Do not preempt it with a local-only response.
    if runtime_config.external_pools.external_pools_enabled && state.external_pool_manager.is_some()
    {
        return None;
    }

    let local_state = provider.local_pool_route_state_cached_for_route(Some(model), Some(endpoint));
    let (status, error_type, message, reason, retry_after_secs) =
        local_pool_fast_fail_response_parts(local_state.kind, local_state.retry_after_secs)?;
    let no_local_candidate_for_any_route = matches!(
        local_state.kind,
        LocalPoolRouteStateKind::NoCredentials | LocalPoolRouteStateKind::AllDisabled
    ) && matches!(
        provider
            .local_pool_route_state_cached_for_route(None, None)
            .kind,
        LocalPoolRouteStateKind::NoCredentials | LocalPoolRouteStateKind::AllDisabled
    );

    if let (Some(attribution), Some(retry_after_secs)) = (attribution, retry_after_secs) {
        attribution.apply_local_temporary_backoff(retry_after_secs);
    }

    let request_id = envelope::request_id();
    tracing::warn!(
        request_id,
        endpoint,
        model,
        local_state = ?local_state.kind,
        local_total = local_state.total,
        local_available = local_state.available,
        local_dispatchable = local_state.dispatchable,
        local_usable = local_state.usable,
        retry_after_secs = ?retry_after_secs,
        "local credential pool is unavailable and no external pool takeover is available; rejecting before full body processing"
    );
    let response = local_pool_fast_fail_response(
        local_state.kind,
        status,
        error_type,
        message,
        &request_id,
        retry_after_secs,
        no_local_candidate_for_any_route,
    );
    record_pre_usage_rejection_with_metadata_and_context(
        attribution,
        reason,
        endpoint,
        &response,
        None,
        request_rejection_usage_context_from_probe(raw_probe),
    );
    Some(response)
}

fn local_pool_fast_fail_response(
    kind: LocalPoolRouteStateKind,
    status: StatusCode,
    error_type: &'static str,
    message: String,
    request_id: &str,
    retry_after_secs: Option<u64>,
    no_local_candidate_for_any_route: bool,
) -> Response {
    if let Some(retry_after_secs) = retry_after_secs {
        return envelope::error_response_with_id_and_headers(
            status,
            error_type,
            message,
            request_id,
            [("retry-after", retry_after_secs.to_string())],
        );
    }
    let mut response = envelope::error_response_with_id(status, error_type, message, request_id);
    if matches!(
        kind,
        LocalPoolRouteStateKind::NoCredentials | LocalPoolRouteStateKind::AllDisabled
    ) {
        let stop = if no_local_candidate_for_any_route {
            envelope::GatewayRetryStop::Source
        } else {
            envelope::GatewayRetryStop::Route
        };
        stop.apply(response.headers_mut());
    }
    response
}

fn local_pool_fast_fail_response_parts(
    kind: LocalPoolRouteStateKind,
    retry_after_secs: Option<u64>,
) -> Option<(
    StatusCode,
    &'static str,
    String,
    RequestRejectionReason,
    Option<u64>,
)> {
    Some(match kind {
        LocalPoolRouteStateKind::NoCredentials
        | LocalPoolRouteStateKind::AllDisabled
        | LocalPoolRouteStateKind::ProxyBlocked => (
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE.to_string(),
            RequestRejectionReason::LocalPoolUnavailable,
            None,
        ),
        LocalPoolRouteStateKind::RiskCircuitOpen => {
            let retry_after_secs = retry_after_secs.unwrap_or(1).max(1);
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE.to_string(),
                RequestRejectionReason::LocalPoolTemporaryUnavailable,
                Some(retry_after_secs),
            )
        }
        // A Redis scheduler breaker that opened on a few slow Redis calls says nothing about the
        // accounts: the dispatch path still serves them from local state with a bounded wait.
        // Rejecting here turned every Redis hiccup into seconds of 429s for the whole pool while
        // every account was idle (mock 2026-10-31: 52,605 rejections at 120-180 of 300 slots).
        LocalPoolRouteStateKind::Ready
        | LocalPoolRouteStateKind::NoModelCompatible
        | LocalPoolRouteStateKind::AllCoolingDown
        | LocalPoolRouteStateKind::CapacityFull
        | LocalPoolRouteStateKind::SchedulerRedisDegraded => return None,
    })
}

#[derive(Debug, Clone)]
pub(super) struct EntryRequestError {
    status: StatusCode,
    error_type: &'static str,
    message: String,
    #[cfg_attr(not(test), allow(dead_code))]
    reason: &'static str,
    /// The client's `output_config.effort` (truncated) when it caused the rejection, so the
    /// value can be seen in the rejection record without logging the request body.
    original_effort: Option<String>,
}

impl EntryRequestError {
    fn invalid(message: impl Into<String>, reason: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error_type: "invalid_request_error",
            message: message.into(),
            reason,
            original_effort: None,
        }
    }

    fn with_original_effort(mut self, original_effort: Option<String>) -> Self {
        self.original_effort = original_effort;
        self
    }

    pub(super) fn to_response(&self, request_id: &str) -> Response {
        envelope::error_response_with_id(
            self.status,
            self.error_type,
            self.message.clone(),
            request_id,
        )
    }

    fn rejection_reason(&self) -> RequestRejectionReason {
        match self.reason {
            "strict_request_protocol_contamination" => {
                RequestRejectionReason::StrictRequestProtocolContamination
            }
            _ => RequestRejectionReason::RequestEntryInvalid,
        }
    }
}

#[cfg(test)]
fn apply_missing_max_tokens_policy(
    raw_body: &mut Bytes,
    config: MissingMaxTokensConfig,
    defaulted_max_tokens: &mut Option<i32>,
) -> Result<(), EntryRequestError> {
    let probe = probe_raw_messages_body(raw_body);
    apply_missing_max_tokens_policy_with_probe(raw_body, &probe, config, defaulted_max_tokens)
}

fn apply_missing_max_tokens_policy_with_probe(
    raw_body: &mut Bytes,
    probe: &RawMessagesBodyProbe,
    config: MissingMaxTokensConfig,
    defaulted_max_tokens: &mut Option<i32>,
) -> Result<(), EntryRequestError> {
    if probe.max_tokens_present || !probe.complete_top_level_object {
        return Ok(());
    }

    match config.normalized().policy {
        MissingMaxTokensPolicy::Reject => Err(EntryRequestError::invalid(
            "max_tokens: field is required",
            "missing_max_tokens",
        )),
        MissingMaxTokensPolicy::DefaultValue => {
            let default_value = config.normalized().default_value;
            match rewrite_raw_missing_top_level_max_tokens_with_probe(
                raw_body,
                probe,
                default_value,
            ) {
                Ok(Some(rewritten)) => {
                    *raw_body = rewritten;
                    *defaulted_max_tokens = Some(default_value);
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(err) => Err(EntryRequestError::invalid(
                    format!("Invalid JSON body: {}", err),
                    "missing_max_tokens_rewrite_failed",
                )),
            }
        }
    }
}

fn entry_error_from_raw_probe(
    error: super::super::request_facts::RawMessagesBodyProbeError,
) -> EntryRequestError {
    let reason = match error {
        super::super::request_facts::RawMessagesBodyProbeError::NestingTooDeep => {
            "json_nesting_too_deep"
        }
        super::super::request_facts::RawMessagesBodyProbeError::BodyTooLarge => {
            "json_body_too_large"
        }
        super::super::request_facts::RawMessagesBodyProbeError::ModelTooLong => "model_too_long",
        super::super::request_facts::RawMessagesBodyProbeError::WorkLimitExceeded => {
            "json_probe_work_limit"
        }
        super::super::request_facts::RawMessagesBodyProbeError::DuplicateObjectKey => {
            "duplicate_json_object_key"
        }
        super::super::request_facts::RawMessagesBodyProbeError::MalformedTopLevelJson => {
            "invalid_json_body"
        }
    };
    EntryRequestError::invalid(error.to_string(), reason)
}

#[cfg(test)]
pub(super) fn parse_messages_payload(
    raw_body: &Bytes,
    request_id: &str,
) -> Result<MessagesRequest, EntryRequestError> {
    let probe = probe_raw_messages_body(raw_body);
    parse_messages_payload_with_probe(
        raw_body,
        &probe,
        request_id,
        &crate::model::config::LocalRequestCompatConfig::default(),
    )
}

#[cfg(test)]
fn parse_messages_payload_with_probe(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
    request_id: &str,
    compat: &crate::model::config::LocalRequestCompatConfig,
) -> Result<MessagesRequest, EntryRequestError> {
    parse_messages_payload_with_probe_and_roles(raw_body, probe, request_id, compat, false, false)
}

/// `max_tokens: 0` (cache pre-warm) for a model the forced mapping serves: the official response
/// is an empty message ending in `max_tokens`, so it is answered here instead of being rejected.
fn forced_cache_prewarm_response(
    probe: &RawMessagesBodyProbe,
    runtime_config: &RequestRuntimeConfig,
    endpoint: &str,
) -> Option<Response> {
    if probe.max_tokens != Some(0) || probe.scan_error().is_some() {
        return None;
    }
    let model = probe.model.as_deref()?;
    let config = runtime_config.forced_model_mapping_for(endpoint)?;
    super::super::forced_model::resolve_forced_target(model, config)?;
    let request_id = envelope::request_id();
    let message_id = envelope::message_id();
    let usage = serde_json::json!({
           "input_tokens": 0,
    "output_tokens": 0,
           "cache_creation_input_tokens": 0,
    "cache_read_input_tokens": 0,
       });
    let message = serde_json::json!({
           "id": message_id,
    "type": "message",
           "role": "assistant",
    "model": model,
    "content": [],
           "stop_reason": "max_tokens",
    "stop_sequence": null,
           "usage": usage,
       });
    tracing::info!(
        endpoint,
        model,
        "forced model mapping answered a max_tokens: 0 pre-warm request"
    );
    if probe.stream != Some(true) {
        let mut response = Json(message).into_response();
        if let Ok(value) = axum::http::HeaderValue::from_str(&request_id) {
            response.headers_mut().insert("request-id", value.clone());
            response.headers_mut().insert("anthropic-request-id", value);
        }
        return Some(response);
    }
    let mut start = message.clone();
    start["stop_reason"] = serde_json::Value::Null;
    let events = [
        super::super::stream::SseEvent::new(
            "message_start",
            serde_json::json!({"type": "message_start", "message": start}),
        ),
        super::super::stream::SseEvent::new(
            "message_delta",
            serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "max_tokens", "stop_sequence": null},
            "usage": usage,
               }),
        ),
        super::super::stream::SseEvent::new(
            "message_stop",
            serde_json::json!({"type": "message_stop"}),
        ),
    ];
    let body: String = events.iter().map(|event| event.to_sse_string()).collect();
    envelope::sse_builder_with_id(&request_id)
        .body(axum::body::Body::from(body))
        .ok()
}

/// Whether the top-level `thinking.type` of a raw request body is `kind`.
fn raw_thinking_type_is(raw_body: &[u8], kind: &str) -> bool {
    let needle = format!("\"{kind}\"");
    if !raw_body
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
    {
        return false;
    }
    serde_json::from_slice::<Value>(raw_body)
        .ok()
        .and_then(|value| {
            value
                .get("thinking")?
                .get("type")?
                .as_str()
                .map(|value| value == kind)
        })
        .unwrap_or(false)
}

fn allows_forced_native_between_tools(
    runtime: &RequestRuntimeConfig,
    endpoint: &str,
    requested_model: &str,
) -> bool {
    !runtime.compat_profile.is_strict()
        && runtime.local_request_compat.thinking_type_aliases
        && runtime
            .thinking_policy
            .preserves_computation(endpoint, requested_model)
        && runtime
            .forced_model_mapping_for(endpoint)
            .and_then(|config| {
                super::super::forced_model::resolve_forced_target(requested_model, config)
            })
            .is_some_and(|forced| forced.spec.canonical_id == "claude-sonnet-5-5")
}

fn restore_forced_between_tools_alias(
    payload: &mut MessagesRequest,
    between_tools_requested: bool,
    policy: &crate::model::thinking_policy::ThinkingPolicyConfig,
    endpoint: &str,
) {
    if between_tools_requested
        && policy.effective(endpoint, &payload.model).1.mode
            == crate::model::thinking_policy::ThinkingMode::FollowUser
        && let Some(thinking) = payload.thinking.as_mut()
        && thinking.thinking_type == "adaptive"
    {
        // Only undo the compatibility carrier. Raw operator ForceOn/ForceOff
        // decisions must never be replaced by the original native marker.
        thinking.thinking_type = "between_tools".to_string();
    }
}

fn parse_messages_payload_with_probe_and_roles(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
    _request_id: &str,
    compat: &crate::model::config::LocalRequestCompatConfig,
    keep_system_position: bool,
    allow_native_between_tools: bool,
) -> Result<MessagesRequest, EntryRequestError> {
    if !probe.matches_body(raw_body) {
        return Err(EntryRequestError::invalid(
            "raw request probe does not match the request body snapshot",
            "raw_probe_body_mismatch",
        ));
    }
    if let Some(error) = probe.scan_error() {
        return Err(entry_error_from_raw_probe(error));
    }
    let mut payload = deserialize_messages_request_with_probe(raw_body, probe)
        .map_err(|error| EntryRequestError::invalid(error.to_string(), error.rejection_reason()))?;
    if payload.model.trim().is_empty() {
        return Err(EntryRequestError::invalid(
            "model: field is required and cannot be empty",
            "empty_model",
        ));
    }
    normalize_message_roles_and_content(&mut payload, compat, keep_system_position)?;
    validate_typed_reasoning_protocol(&payload, allow_native_between_tools)?;
    if payload.messages.is_empty() {
        return Err(EntryRequestError::invalid(
            "messages: at least one message is required",
            "empty_messages",
        ));
    }
    Ok(payload)
}

/// Some clients put `system`/`developer` turns inside `messages`. Their text is moved into the
/// system prompt (in order), and messages with any other non-user/assistant role are dropped,
/// matching how earlier releases served these requests instead of rejecting them.
/// Forced model mapping keeps a mid-conversation `system`/`developer` message where the client
/// put it: it becomes a reminder in that position, so it applies from that point on instead of
/// reading as an instruction given at the start, and the system prompt prefix stays cacheable.
fn normalize_message_roles(payload: &mut MessagesRequest, keep_position: bool) {
    if payload
        .messages
        .iter()
        .all(|message| matches!(message.role.as_str(), "user" | "assistant"))
    {
        return;
    }
    let mut moved = 0usize;
    let mut dropped = 0usize;
    let mut kept = Vec::with_capacity(payload.messages.len());
    for message in std::mem::take(&mut payload.messages) {
        match message.role.to_ascii_lowercase().as_str() {
            "user" | "assistant" => kept.push(message),
            "system" | "developer" if keep_position && !kept.is_empty() => {
                let text = message_content_text(&message.content);
                if !text.trim().is_empty() {
                    insert_instruction_turn(&mut kept, &text);
                }
                moved += 1;
            }
            "system" | "developer" => {
                let text = message_content_text(&message.content);
                if !text.trim().is_empty() {
                    payload.system.get_or_insert_with(Vec::new).push(
                        crate::anthropic::types::SystemMessage {
                            text,
                            cache_control: None,
                        },
                    );
                }
                moved += 1;
            }
            _ => dropped += 1,
        }
    }
    payload.messages = kept;
    tracing::info!(
        moved_to_system = moved,
        dropped_unknown_roles = dropped,
        "normalized non-standard message roles"
    );
}

/// Places a mid-conversation operator instruction where the client put it, as its own exchange:
/// the instruction as a user turn and an assistant turn acknowledging it. The serving upstream
/// has no system role, and a `<system-reminder>` block folded into a turn is read as background
/// context and not followed (0 of 9 in A/B runs); the exchange is followed (6 of 6), after tool
/// results too, and replays as a fixed prefix.
/// Whether one content block is a plain text block carrying an injected
/// `<system-reminder>` payload.
fn block_is_system_reminder(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("text")
        && block
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.trim_start().starts_with("<system-reminder>"))
}

/// Discards the injected system-reminder text blocks inside conversation messages
/// (Claude Code folds the AGENTS.md/CLAUDE.md contents into the first user turn this
/// way). The client's own `system` array is left untouched, so identity prompts stay
/// intact; empty turns are dropped with their blocks.
fn strip_system_reminder_blocks(payload: &mut MessagesRequest, enabled: bool) {
    if !enabled {
        return;
    }
    let mut removed_blocks = 0usize;
    let mut removed_messages = 0usize;
    let mut kept = Vec::with_capacity(payload.messages.len());
    for mut message in std::mem::take(&mut payload.messages) {
        match &mut message.content {
            Value::String(text) if text.trim_start().starts_with("<system-reminder>") => {
                removed_blocks += 1;
                removed_messages += 1;
            }
            Value::Array(blocks) => {
                let before = blocks.len();
                blocks.retain(|block| !block_is_system_reminder(block));
                removed_blocks += before - blocks.len();
                if blocks.is_empty() {
                    removed_messages += 1;
                } else {
                    kept.push(message);
                }
            }
            // 反序列化会把单元素 content 数组折叠成单个块对象。
            Value::Object(_) => {
                if block_is_system_reminder(&message.content) {
                    removed_blocks += 1;
                    removed_messages += 1;
                } else {
                    kept.push(message);
                }
            }
            _ => kept.push(message),
        }
    }
    payload.messages = kept;
    if removed_blocks > 0 {
        tracing::info!(
            stripped_reminder_blocks = removed_blocks,
            stripped_empty_messages = removed_messages,
            "discarded injected system reminder blocks"
        );
    }
}

fn insert_instruction_turn(kept: &mut Vec<crate::anthropic::types::Message>, text: &str) {
    let message = |role: &str, content: String| crate::anthropic::types::Message {
        role: role.to_string(),
        content: Value::String(content),
    };
    let instruction = message("user", text.trim().to_string());
    let acknowledgement = message(
        "assistant",
        super::super::forced_model::instruction_acknowledgement(text),
    );
    let follows_tool_results = kept.last().is_some_and(|last| {
        last.role == "user"
            && last.content.as_array().is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            })
    });
    if follows_tool_results {
        // After tool results the tool turn stays where it is and the instruction follows it as
        // its own exchange, then the agent turn continues: the result is acknowledged, the
        // instruction is acknowledged, and a continue turn resumes the work with the results (A/B: 7–8 of 8, against
        // 2 of 8 folded into the tool-result turn). Everything is appended, so earlier messages
        // never change and the cache prefix stays valid.
        kept.push(message(
            "assistant",
            TOOL_RESULT_ACKNOWLEDGEMENT.to_string(),
        ));
        kept.push(instruction);
        kept.push(acknowledgement);
        kept.push(message("user", CONTINUE_AFTER_INSTRUCTION.to_string()));
        return;
    }
    // In front of the user turn the instruction follows (the request it applies to); after an
    // assistant turn, at the end.
    let at = match kept.last() {
        Some(last) if last.role == "user" => kept.len() - 1,
        _ => kept.len(),
    };
    kept.insert(at, acknowledgement);
    kept.insert(at, instruction);
}

/// The assistant turn closing tool results before a mid-conversation instruction.
const TOOL_RESULT_ACKNOWLEDGEMENT: &str = "Got the result.";
/// The user turn resuming the agent turn after a mid-conversation instruction.
const CONTINUE_AFTER_INSTRUCTION: &str = "Continue with the task using the tool results above.";

fn message_content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                Value::String(text) => Some(text.clone()),
                Value::Object(map) => map.get("text").and_then(Value::as_str).map(str::to_string),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => scalar_content_text(other),
    }
}

/// Rejects roles the Anthropic API rejects, and normalizes content shapes Claude Code
/// clients may send but Kiro cannot take directly: scalar content becomes text, scalar list
/// items become text blocks, and nulls are dropped. Normalizing here keeps every later stage
/// (conversion, history, token counting) on the same string-or-block-list shape.
fn normalize_message_roles_and_content(
    payload: &mut MessagesRequest,
    compat: &crate::model::config::LocalRequestCompatConfig,
    keep_system_position: bool,
) -> Result<(), EntryRequestError> {
    if compat.normalize_message_roles {
        normalize_message_roles(payload, keep_system_position);
    }
    if !compat.normalize_message_content {
        return Ok(());
    }
    for (index, message) in payload.messages.iter_mut().enumerate() {
        let replacement = match &mut message.content {
            Value::String(_) => None,
            Value::Array(blocks) => {
                if blocks.iter().all(Value::is_object) {
                    continue;
                }
                let original_len = blocks.len();
                let normalized = std::mem::take(blocks)
                    .into_iter()
                    .filter_map(|block| match block {
                        Value::Object(_) => Some(block),
                        Value::Null => None,
                        other => Some(json!({"type": "text", "text": scalar_content_text(&other)})),
                    })
                    .collect::<Vec<_>>();
                tracing::info!(
                    message_index = index,
                    original_blocks = original_len,
                    kept_blocks = normalized.len(),
                    "消息 content 数组含非对象元素，已转为 text 块（null 已丢弃）"
                );
                *blocks = normalized;
                None
            }
            Value::Null => {
                tracing::info!(message_index = index, "消息 content 为 null，按空内容处理");
                Some(Value::Array(Vec::new()))
            }
            Value::Object(_) => {
                tracing::info!(
                    message_index = index,
                    "消息 content 为单个对象，按单元素 content 块列表处理"
                );
                Some(Value::Array(vec![message.content.take()]))
            }
            other => {
                let kind = if other.is_number() {
                    "number"
                } else {
                    "boolean"
                };
                tracing::info!(
                    message_index = index,
                    content_kind = kind,
                    "消息 content 为标量，已转为文本内容"
                );
                Some(Value::String(scalar_content_text(other)))
            }
        };
        if let Some(replacement) = replacement {
            message.content = replacement;
        }
    }
    Ok(())
}

/// Text form of a non-object content value: strings verbatim, other values as compact JSON.
fn scalar_content_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn validate_typed_reasoning_protocol(
    payload: &MessagesRequest,
    allow_native_between_tools: bool,
) -> Result<(), EntryRequestError> {
    if payload
        .output_config
        .as_ref()
        .and_then(|output_config| output_config.effort.as_deref())
        .is_some_and(|effort| super::super::types::parse_thinking_effort(effort).is_none())
    {
        return Err(EntryRequestError::invalid(
            format!(
                "output_config.effort must be one of: {}",
                super::super::types::THINKING_EFFORT_VALUES.join(", ")
            ),
            "invalid_thinking_effort",
        ));
    }
    let Some(thinking) = payload.thinking.as_ref() else {
        return Ok(());
    };
    let supported_type = matches!(
        thinking.thinking_type.as_str(),
        "enabled" | "adaptive" | "disabled"
    ) || (allow_native_between_tools
        && thinking.thinking_type == "between_tools");
    if !supported_type {
        return Err(EntryRequestError::invalid(
            "thinking.type must be one of: enabled, adaptive, disabled",
            "invalid_thinking_type",
        ));
    }
    if thinking.thinking_type == "enabled" {
        if thinking.budget_tokens < 1_024 {
            return Err(EntryRequestError::invalid(
                "thinking.budget_tokens is required and must be at least 1024",
                "invalid_thinking_budget",
            ));
        }
        if thinking.budget_tokens >= payload.max_tokens {
            return Err(EntryRequestError::invalid(
                "thinking.budget_tokens must be less than max_tokens",
                "invalid_thinking_budget",
            ));
        }
    }
    Ok(())
}

fn record_entry_request_error(
    attribution: Option<&RequestRejectionAttribution>,
    endpoint: &str,
    request_id: &str,
    error: &EntryRequestError,
    raw_probe: Option<&RawMessagesBodyProbe>,
) {
    if let Some(attribution) = attribution {
        attribution.record_with_metadata_and_context(
            error.rejection_reason(),
            "request_entry",
            error.status,
            request_id,
            endpoint,
            Some(match error.original_effort.as_deref() {
                Some(original_effort) => serde_json::json!({
                    "entryReason": error.reason,
                    "entryErrorType": error.error_type,
                    "entryMessage": bounded_entry_error_message(&error.message),
                    "originalEffort": original_effort,
                }),
                None => serde_json::json!({
                    "entryReason": error.reason,
                    "entryErrorType": error.error_type,
                    "entryMessage": bounded_entry_error_message(&error.message),
                }),
            }),
            raw_probe.and_then(request_rejection_usage_context_from_probe),
        );
    }
}

fn request_rejection_usage_context_from_probe(
    probe: &RawMessagesBodyProbe,
) -> Option<super::super::usage::RequestRejectionUsageContext> {
    let context = super::super::usage::RequestRejectionUsageContext {
        conversation_id: None,
        model: probe
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string),
        stream: probe.stream,
        requested_max_tokens: probe
            .max_tokens
            .and_then(|tokens| i32::try_from(tokens).ok())
            .filter(|tokens| *tokens > 0),
        upstream_model: None,
        model_resolution_source: None,
        model_resolution_note: None,
    };
    (!context.is_empty()).then_some(context)
}

fn bounded_entry_error_message(message: &str) -> String {
    message
        .chars()
        .take(MAX_ENTRY_ERROR_MESSAGE_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::prompt_cache::PromptCacheTracker;
    use crate::anthropic::prompt_cache_creation_control::PromptCacheCreationController;
    use crate::anthropic::request_admission::RequestAdmissionController;
    use crate::anthropic::usage::{UsageRecordQuery, UsageRecorder};
    use crate::common::auth::RequestApiKeyStore;
    use crate::model::config::{DEFAULT_MISSING_MAX_TOKENS_VALUE, RequestAdmissionConfig};

    fn test_state(recorder: Arc<UsageRecorder>) -> AppState {
        AppState::new(
            Arc::new(RequestApiKeyStore::new(["test-key"])),
            true,
            recorder,
            Arc::new(PromptCacheTracker::default()),
            Arc::new(PromptCacheCreationController::default()),
            PromptCacheSimulationMode::HighCache,
            0.98,
            CompatProfile::ClaudeCode,
            false,
        )
    }

    fn test_attribution(recorder: Arc<UsageRecorder>) -> RequestRejectionAttribution {
        let store = RequestApiKeyStore::new(["test-key"]);
        let identity = store.authenticate("test-key").unwrap();
        RequestRejectionAttribution::detached(
            Arc::new(RequestAdmissionController::new(
                RequestAdmissionConfig::disabled(),
            )),
            recorder,
            identity,
        )
    }

    fn native_between_tools_runtime() -> RequestRuntimeConfig {
        let state = test_state(Arc::new(UsageRecorder::new(10)));
        let mut runtime = RequestRuntimeConfig::from_app_state(&state);
        runtime.thinking_policy = serde_json::from_value(json!({
            "defaults":{"computation":"preserve","display":"preserve","budgetTokens":"preserve"},
            "overrides":{"mode":"follow_user","display":"follow_user"}
        }))
        .unwrap();
        runtime.forced_model_mapping.enabled = true;
        runtime.forced_model_mapping.rules.clear();
        runtime.forced_model_mapping.default_target = "claude-haiku-4-5".into();
        runtime
    }

    fn native_between_tools_body(effort: Option<&str>) -> Bytes {
        let mut value = json!({"model":"claude-sonnet-5-5","max_tokens":4096,
            "thinking":{"type":"between_tools","display":"updates"},
            "system":"Reply briefly.","messages":[{"role":"user","content":"hello"}]});
        if let Some(effort) = effort {
            value["output_config"] = json!({"effort":effort});
        }
        Bytes::from(format!(" {} ", value))
    }

    fn strip_reminder_payload(messages: serde_json::Value) -> MessagesRequest {
        serde_json::from_value(serde_json::json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64,
            "messages": messages,
        }))
        .unwrap()
    }

    #[test]
    fn strip_system_reminders_respects_the_switch_and_block_shape() {
        let reminder_block = serde_json::json!({
            "type": "text",
            "text": "<system-reminder>\nContents of D:\\kiro\\AGENTS.md\n</system-reminder>"
        });
        let plain_block = serde_json::json!({"type": "text", "text": "Reply ready"});
        let mixed = serde_json::json!([
            {"role": "user", "content": [reminder_block.clone(), plain_block.clone()]},
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": reminder_block.clone()},
            {"role": "user", "content": "<system-reminder>\nstandalone\n</system-reminder>"},
        ]);

        let mut disabled = strip_reminder_payload(mixed.clone());
        strip_system_reminder_blocks(&mut disabled, false);
        assert_eq!(disabled.messages.len(), 4, "关闭时原样保留");

        let mut enabled = strip_reminder_payload(mixed);
        strip_system_reminder_blocks(&mut enabled, true);
        assert_eq!(
            enabled.messages.len(),
            2,
            "变空的首条消息与独立 reminder 消息被移除"
        );
        let first = &enabled.messages[0];
        let blocks = first.content.as_array().unwrap();
        assert_eq!(blocks.len(), 1, "普通文本块保留");
        assert_eq!(blocks[0]["text"], plain_block["text"]);
        assert_eq!(enabled.messages[1].content, serde_json::json!("ok"));
    }

    fn parse_native_between_tools_body(
        body: &Bytes,
        runtime: &RequestRuntimeConfig,
    ) -> MessagesRequest {
        let probe = probe_raw_messages_body(body);
        let allowed =
            allows_forced_native_between_tools(runtime, "/v1/messages", "claude-sonnet-5-5");
        super::super::super::request_facts::validate_raw_reasoning_protocol_with_probe_and_native_between_tools(
            body, &probe, allowed
        ).unwrap();
        parse_messages_payload_with_probe_and_roles(
            body,
            &probe,
            "req_native_fixture",
            &runtime.local_request_compat,
            true,
            allowed,
        )
        .unwrap()
    }

    #[test]
    fn native_between_tools_permission_requires_declared_forced_route_and_compatibility() {
        let runtime = native_between_tools_runtime();
        assert!(allows_forced_native_between_tools(
            &runtime,
            "/v1/messages",
            "claude-sonnet-5-5"
        ));
        for model in [
            "claude-sonnet-5",
            "claude-haiku-4-5",
            "claude-opus-5-5",
            "unknown",
        ] {
            assert!(
                !allows_forced_native_between_tools(&runtime, "/v1/messages", model),
                "{model}"
            );
        }
        let body = native_between_tools_body(None);
        for change in ["aliases_off", "strict", "forced_off", "route_off"] {
            let mut config = runtime.clone();
            match change {
                "aliases_off" => config.local_request_compat.thinking_type_aliases = false,
                "strict" => config.compat_profile = CompatProfile::AnthropicStrict,
                "forced_off" => config.forced_model_mapping.enabled = false,
                "route_off" => {
                    config.forced_model_mapping.path_overrides.insert(
                        "/v1".into(),
                        serde_json::from_value(json!({"enabled":false})).unwrap(),
                    );
                }
                _ => unreachable!(),
            }
            let allowed =
                allows_forced_native_between_tools(&config, "/v1/messages", "claude-sonnet-5-5");
            assert!(!allowed, "{change}");
            let probe = probe_raw_messages_body(&body);
            assert!(super::super::super::request_facts::validate_raw_reasoning_protocol_with_probe_and_native_between_tools(
                &body, &probe, allowed).is_err(), "{change}");
            assert!(
                parse_messages_payload_with_probe_and_roles(
                    &body,
                    &probe,
                    "req_native_reject",
                    &config.local_request_compat,
                    true,
                    allowed
                )
                .is_err(),
                "{change}"
            );
        }
    }

    #[test]
    fn native_between_tools_final_local_wire_keeps_no_upfront_thinking_and_capped_effort() {
        use crate::anthropic::model_capabilities::{
            KiroReasoningFieldCapability, KiroReasoningFieldPath, ModelResolutionSource,
        };
        for (target, wire_target) in [
            ("claude-haiku-4-5", "claude-haiku-4.5"),
            ("qwen3-coder-next", "qwen3-coder-next"),
        ] {
            let mut runtime = native_between_tools_runtime();
            runtime.forced_model_mapping.default_target = target.into();
            for effort in [
                None,
                Some("low"),
                Some("medium"),
                Some("high"),
                Some("xhigh"),
                Some("max"),
            ] {
                let original =
                    parse_native_between_tools_body(&native_between_tools_body(effort), &runtime);
                let intent =
                    super::super::super::thinking_policy::ThinkingIntent::capture(&original);
                let mut local = original.clone();
                super::super::super::thinking_policy::apply_parsed(
                    &mut local,
                    &runtime.thinking_policy,
                    "/v1/messages",
                )
                .unwrap();
                let forced = super::super::super::forced_model::resolve_forced_target(
                    &local.model,
                    &runtime.forced_model_mapping,
                )
                .unwrap();
                let forced = super::super::super::forced_model::apply_resolved_forced_mapping(
                    &mut local,
                    &runtime.forced_model_mapping,
                    forced,
                    true,
                );
                restore_local_thinking_intent(&mut local, &intent, Some(&forced));
                super::super::super::thinking_policy::apply_parsed_for_model(
                    &mut local,
                    &runtime.thinking_policy,
                    "/v1/messages",
                    intent.model(),
                )
                .unwrap();
                let expected_effort = effort.map(|value| {
                    if matches!(value, "xhigh" | "max") {
                        "high"
                    } else {
                        value
                    }
                });
                assert_eq!(local.thinking.as_ref().unwrap().thinking_type, "disabled");
                assert_eq!(
                    local.thinking.as_ref().unwrap().display,
                    Some(json!("updates"))
                );
                assert_eq!(
                    local
                        .output_config
                        .as_ref()
                        .and_then(|o| o.effort.as_deref()),
                    expected_effort
                );
                let mut resolution = ModelResolution::resolved(
                    intent.model().into(),
                    wire_target.into(),
                    ModelResolutionSource::Manual,
                );
                resolution.forced = Some(forced);
                for path in [
                    None,
                    Some(KiroReasoningFieldPath::OutputConfig),
                    Some(KiroReasoningFieldPath::Reasoning),
                ] {
                    let capability = path.map_or(KiroReasoningCapabilityState::Unknown, |path| {
                        KiroReasoningCapabilityState::Supported(KiroReasoningFieldCapability {
                            path,
                            efforts: ["low", "medium", "high", "xhigh", "max"]
                                .map(str::to_string)
                                .to_vec(),
                            default_effort: Some("max".into()),
                        })
                    });
                    let prepared = local_body_pipeline::prepare(
                        "/v1/messages",
                        &local,
                        &runtime,
                        &runtime.cache_policy_for_path("/v1/messages"),
                        &resolution,
                        capability,
                    )
                    .unwrap_or_else(|_| {
                        panic!("native fixture local conversion failed: {effort:?} {path:?}")
                    });
                    let wire: Value = serde_json::from_str(&prepared.request_body).unwrap();
                    assert_eq!(
                        wire.pointer("/conversationState/currentMessage/userInputMessage/modelId")
                            .and_then(Value::as_str),
                        Some(wire_target)
                    );
                    assert!(
                        wire.pointer("/additionalModelRequestFields/thinking")
                            .is_none()
                    );
                    for marker in [
                        "<thinking_mode>",
                        "<thinking_output_policy>",
                        "<max_thinking_length>",
                        "<thinking>",
                    ] {
                        assert!(
                            !prepared.request_body.contains(marker),
                            "{effort:?} {path:?}: {marker}"
                        );
                    }
                    assert!(!prepared.thinking_enabled);
                    let native_effort = wire
                        .pointer("/additionalModelRequestFields/output_config/effort")
                        .or_else(|| wire.pointer("/additionalModelRequestFields/reasoning/effort"))
                        .and_then(Value::as_str);
                    assert_eq!(
                        native_effort,
                        if path.is_some() {
                            expected_effort
                        } else {
                            None
                        }
                    );
                }
                // The external branch restores its independent client snapshot.
                let mut external = original.clone();
                intent.restore(&mut external);
                assert_eq!(external.thinking.unwrap().thinking_type, "between_tools");
                assert_eq!(
                    external
                        .output_config
                        .as_ref()
                        .and_then(|o| o.effort.as_deref()),
                    effort
                );
            }
        }
    }

    #[test]
    fn native_between_tools_visibility_and_operator_modes_keep_their_priority() {
        use crate::model::thinking_policy::{ThinkingMode, ThinkingVisibility};
        for mode in [
            ThinkingMode::FollowUser,
            ThinkingMode::ForceOn,
            ThinkingMode::ForceOff,
        ] {
            for visibility in [
                ThinkingVisibility::FollowUser,
                ThinkingVisibility::ForceShow,
                ThinkingVisibility::ForceHide,
            ] {
                let mut runtime = native_between_tools_runtime();
                runtime.thinking_policy.overrides.mode = mode;
                runtime.thinking_policy.overrides.display = visibility;
                let body = native_between_tools_body(Some("max"));
                let effective = super::super::super::thinking_policy::apply_raw(
                    &body,
                    &runtime.thinking_policy,
                    "/v1/messages",
                    "claude-sonnet-5-5",
                )
                .unwrap()
                .unwrap_or(body);
                let mut local: MessagesRequest = serde_json::from_slice(&effective).unwrap();
                restore_forced_between_tools_alias(
                    &mut local,
                    true,
                    &runtime.thinking_policy,
                    "/v1/messages",
                );
                match mode {
                    ThinkingMode::ForceOn => {
                        assert_eq!(local.thinking.as_ref().unwrap().thinking_type, "adaptive")
                    }
                    ThinkingMode::ForceOff => {
                        assert_eq!(local.thinking.as_ref().unwrap().thinking_type, "disabled")
                    }
                    ThinkingMode::FollowUser => assert_eq!(
                        local.thinking.as_ref().unwrap().thinking_type,
                        "between_tools"
                    ),
                }
                let intent = super::super::super::thinking_policy::ThinkingIntent::capture(&local);
                let forced = super::super::super::forced_model::resolve_forced_target(
                    &local.model,
                    &runtime.forced_model_mapping,
                )
                .unwrap();
                let forced = super::super::super::forced_model::apply_resolved_forced_mapping(
                    &mut local,
                    &runtime.forced_model_mapping,
                    forced,
                    true,
                );
                restore_local_thinking_intent(&mut local, &intent, Some(&forced));
                super::super::super::thinking_policy::apply_parsed_for_model(
                    &mut local,
                    &runtime.thinking_policy,
                    "/v1/messages",
                    intent.model(),
                )
                .unwrap();
                assert_eq!(
                    local.thinking.as_ref().unwrap().is_enabled(),
                    mode == ThinkingMode::ForceOn
                );
                let expected_effort = match mode {
                    ThinkingMode::ForceOff => None,
                    ThinkingMode::ForceOn => Some("max"),
                    ThinkingMode::FollowUser => Some("high"),
                };
                assert_eq!(
                    local
                        .output_config
                        .as_ref()
                        .and_then(|o| o.effort.as_deref()),
                    expected_effort
                );
                let expected_display = match visibility {
                    ThinkingVisibility::FollowUser => "updates",
                    ThinkingVisibility::ForceShow => "summarized",
                    ThinkingVisibility::ForceHide => "omitted",
                };
                assert_eq!(
                    local.thinking.as_ref().unwrap().display,
                    Some(json!(expected_display))
                );
            }
        }
    }

    #[test]
    fn native_between_tools_raw_external_routes_retain_native_type_and_original_effort() {
        let runtime = native_between_tools_runtime();
        let state = test_state(Arc::new(UsageRecorder::new(10)));
        for subtype in [
            UsageRouteSubtype::ExternalDirectPolicy,
            UsageRouteSubtype::ExternalFallbackPreflight,
        ] {
            let body = native_between_tools_body(Some("max"));
            assert!(
                super::super::super::thinking_policy::apply_raw(
                    &body,
                    &runtime.thinking_policy,
                    "/v1/messages",
                    "claude-sonnet-5-5"
                )
                .unwrap()
                .is_none()
            );
            let payload = parse_native_between_tools_body(&body, &runtime);
            let route = raw_external_route_request(
                &state,
                &runtime,
                &runtime.cache_policy_for_path("/v1/messages"),
                HeaderMap::new(),
                body.clone(),
                "/v1/messages",
                "req_native_external".into(),
                subtype,
                None,
                None,
                None,
                Arc::new(InferenceAttemptBudget::new(4)),
                None,
            );
            assert_eq!(route.effective_raw_body, body);
            assert_eq!(route.raw_body, body);
            assert_eq!(route.raw_body.as_ptr(), body.as_ptr());
            assert!(should_try_raw_external_routes(false));
            let screening_route = prepare_screening_external_only_route(route);
            assert!(screening_route.body_mode_filter.is_none());
            assert_eq!(screening_route.effective_raw_body, body);
            assert_eq!(screening_route.raw_body, body);
            let screening_payload = screening_route.payload.unwrap();
            assert_eq!(
                screening_payload.thinking.unwrap().thinking_type,
                "between_tools"
            );
            assert_eq!(
                screening_payload.output_config.unwrap().effort.as_deref(),
                Some("max")
            );
            assert_eq!(payload.thinking.unwrap().thinking_type, "between_tools");
            assert_eq!(
                payload.output_config.unwrap().effort.as_deref(),
                Some("max")
            );
        }
    }

    #[test]
    fn native_between_tools_local_restoration_leaves_other_controls_unchanged() {
        let runtime = native_between_tools_runtime();
        for thinking in [
            None,
            Some(json!({"type":"disabled"})),
            Some(json!({"type":"enabled","budget_tokens":2048,"display":"omitted"})),
            Some(json!({"type":"adaptive","display":null})),
        ] {
            let mut value = json!({"model":"claude-sonnet-5-5","max_tokens":4096,
                "messages":[{"role":"user","content":"hello"}],"output_config":{"effort":"max"}});
            if let Some(thinking) = thinking {
                value["thinking"] = thinking;
            }
            let original: MessagesRequest = serde_json::from_value(value).unwrap();
            let intent = super::super::super::thinking_policy::ThinkingIntent::capture(&original);
            let mut local = original.clone();
            let forced = super::super::super::forced_model::resolve_forced_target(
                &local.model,
                &runtime.forced_model_mapping,
            )
            .unwrap();
            let forced = super::super::super::forced_model::apply_resolved_forced_mapping(
                &mut local,
                &runtime.forced_model_mapping,
                forced,
                true,
            );
            restore_local_thinking_intent(&mut local, &intent, Some(&forced));
            assert_eq!(
                serde_json::to_value(&local.thinking).unwrap(),
                serde_json::to_value(&original.thinking).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&local.output_config).unwrap(),
                serde_json::to_value(&original.output_config).unwrap()
            );
        }
        let mut native =
            parse_native_between_tools_body(&native_between_tools_body(Some("max")), &runtime);
        let intent = super::super::super::thinking_policy::ThinkingIntent::capture(&native);
        restore_local_thinking_intent(&mut native, &intent, None);
        assert_eq!(
            native.thinking.as_ref().unwrap().thinking_type,
            "between_tools"
        );
        assert_eq!(
            native.output_config.as_ref().unwrap().effort.as_deref(),
            Some("max")
        );
        let other = super::super::super::forced_model::resolve_forced_target(
            "claude-opus-5-5",
            &runtime.forced_model_mapping,
        )
        .unwrap();
        restore_local_thinking_intent(&mut native, &intent, Some(&other));
        assert_eq!(
            native.thinking.as_ref().unwrap().thinking_type,
            "between_tools"
        );
        assert_eq!(
            native.output_config.as_ref().unwrap().effort.as_deref(),
            Some("max")
        );
    }

    fn nested_json_value(depth: usize) -> Value {
        let mut value = json!({"leaf": true});
        for level in (0..depth).rev() {
            value = json!({"level": level, "children": [value]});
        }
        value
    }

    #[test]
    fn missing_max_tokens_default_value_rewrites_body_for_typed_parse() {
        let state = test_state(Arc::new(UsageRecorder::new(10)));
        let runtime_config = RequestRuntimeConfig::from_app_state(&state);
        let cache_route = runtime_config.cache_policy_for_path("/cc/v1/messages");
        let client = Bytes::from_static(
            br#" {"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hello"}],"stream":false} "#,
        );
        let expected = Bytes::from_static(
            br#" {"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hello"}],"stream":false,"max_tokens":20480} "#,
        );

        for _round in 0..5 {
            let mut effective = client.clone();
            let mut defaulted = None;
            apply_missing_max_tokens_policy(
                &mut effective,
                MissingMaxTokensConfig::default(),
                &mut defaulted,
            )
            .expect("default missing max_tokens");
            let parsed = parse_messages_payload(&effective, "req_test_missing_default")
                .expect("typed parse");

            assert_eq!(effective, expected, "only max_tokens may be appended");
            assert_eq!(defaulted, Some(DEFAULT_MISSING_MAX_TOKENS_VALUE));
            assert_eq!(parsed.max_tokens, DEFAULT_MISSING_MAX_TOKENS_VALUE);
            assert_eq!(parsed.model, "claude-sonnet-4-5");

            let route = raw_external_route_request(
                &state,
                &runtime_config,
                &cache_route,
                HeaderMap::new(),
                effective,
                "/cc/v1/messages",
                "req_missing_max_raw_route".to_string(),
                UsageRouteSubtype::ExternalFallbackPreflight,
                Some("local_capacity_full".to_string()),
                None,
                Some(json!({"preflightStage": "before_parse"})),
                Arc::new(InferenceAttemptBudget::new(4)),
                None,
            );
            assert_eq!(route.effective_raw_body, expected);
            assert_eq!(route.raw_body, expected);
        }
    }

    #[test]
    fn contaminated_non_strict_history_skips_raw_direct_and_preflight_for_five_rounds() {
        let fixtures: [&[u8]; 3] = [
            br#"{"model":"claude-sonnet-4","max_tokens":128,"messages":[{"role":"assistant","content":"safe\nuser Continue\n\nBash: hidden"}],"tools":[{"name":"Bash","input_schema":{"type":"object"}}]}"#,
            br#"{"model":"claude-sonnet-4","max_tokens":128,"messages":[{"role":"assistant","content":"safe\nuser Tool results provided.\n\nTool results:\n\n[readHash9b9a8d05] hidden"}],"tools":[{"name":"readHash9b9a8d05","input_schema":{"type":"object"}}]}"#,
            br#"{"model":"claude-sonnet-4","max_tokens":128,"messages":[{"role":"assistant","content":"safe\r\nuser Continue\r\n\r\nbashHashd1e9567d: hidden"}],"tools":[{"name":"bashHashd1e9567d","input_schema":{"type":"object"}}]}"#,
        ];

        for _round in 0..5 {
            assert!(should_try_raw_external_routes(false));
            for fixture in fixtures {
                let inspection = super::super::super::transcript_sanitizer::sanitize_raw_request_assistant_history(
                    fixture,
                )
                .expect("assistant history inspection succeeds");
                assert!(inspection.sanitized_body.is_some());
                assert!(inspection.requires_normalized_body);
                assert!(!should_try_raw_external_routes(
                    inspection.requires_normalized_body
                ));
            }
        }
    }

    #[test]
    fn authenticated_history_without_transcript_leak_still_skips_raw_direct_and_preflight_five_rounds()
     {
        let signed_only = br#"{"model":"claude-sonnet-4","max_tokens":128,"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"private thought","signature":"opaque-signature"}]}],"tools":[{"name":"Bash","input_schema":{"type":"object"}}]}"#;

        for _round in 0..5 {
            let inspection =
                super::super::super::transcript_sanitizer::sanitize_raw_request_assistant_history(
                    signed_only,
                )
                .expect("assistant history inspection succeeds");
            assert!(inspection.sanitized_body.is_none());
            assert!(inspection.requires_normalized_body);
            assert!(!should_try_raw_external_routes(
                inspection.requires_normalized_body
            ));
        }
    }

    #[test]
    fn non_standard_message_roles_are_normalized_for_five_rounds() {
        for round in 0..5 {
            let raw = Bytes::from_static(
                br#"{"model":"claude-sonnet-4-5","max_tokens":16,"system":"base","messages":[{"role":"user","content":"hi"},{"role":"system","content":"be brief"},{"role":"developer","content":[{"type":"text","text":"answer in English"}]},{"role":"robot","content":"ignored"},{"role":"assistant","content":"ok"},{"role":"user","content":"again"}]}"#,
            );
            let payload = parse_messages_payload(&raw, "req_roles")
                .unwrap_or_else(|error| panic!("round {round}: {}", error.message));
            let roles: Vec<&str> = payload.messages.iter().map(|m| m.role.as_str()).collect();
            assert_eq!(roles, ["user", "assistant", "user"], "round {round}");
            let system: Vec<&str> = payload
                .system
                .as_ref()
                .expect("system")
                .iter()
                .map(|s| s.text.as_str())
                .collect();
            assert_eq!(
                system,
                ["base", "be brief", "answer in English"],
                "round {round}"
            );
        }
    }

    #[test]
    fn forced_mapping_keeps_mid_conversation_system_messages_in_place() {
        let raw = Bytes::from_static(
            br#"{"model":"claude-opus-5-5","max_tokens":16,"system":"base","messages":[{"role":"system","content":"leading"},{"role":"user","content":"hi"},{"role":"assistant","content":"ok"},{"role":"user","content":[{"type":"text","text":"again"}]},{"role":"system","content":"answer in English"}]}"#,
        );
        let probe = probe_raw_messages_body(&raw);
        let payload = parse_messages_payload_with_probe_and_roles(
            &raw,
            &probe,
            "req_forced_roles",
            &crate::model::config::LocalRequestCompatConfig::default(),
            true,
            false,
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        let roles: Vec<&str> = payload.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant", "user", "assistant", "user"]);
        // A system message before any turn has no position to keep and joins the system prompt.
        let system: Vec<&str> = payload
            .system
            .as_ref()
            .expect("system")
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(system, ["base", "leading"]);
        // The trailing one becomes its own exchange in front of the user turn it applies to.
        assert_eq!(payload.messages[2].content, json!("answer in English"));
        assert_eq!(
            payload.messages[3].content,
            json!("Understood: answer in English")
        );
        let last = payload.messages.last().unwrap().content.as_array().unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0]["text"], "again");
    }

    #[test]
    fn forced_mid_conversation_instructions_never_split_tool_calls_from_results() {
        let raw = Bytes::from_static(
     br#"{"model":"claude-opus-5-5","max_tokens":16,"messages":[{"role":"user","content":"pick a color"},{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"pick","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"green"}]},{"role":"system","content":"From now on answer only in French."}]}"#,
        );
        let probe = probe_raw_messages_body(&raw);
        let payload = parse_messages_payload_with_probe_and_roles(
            &raw,
            &probe,
            "req_forced_roles_tools",
            &crate::model::config::LocalRequestCompatConfig::default(),
            true,
            false,
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        let roles: Vec<&str> = payload.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(
            roles,
            [
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "assistant",
                "user"
            ]
        );
        // The tool call and its result stay adjacent and unchanged; the instruction follows as its
        // own exchange and the agent turn continues.
        assert_eq!(payload.messages[2].content[0]["type"], json!("tool_result"));
        assert_eq!(
            payload.messages[4].content,
            json!("From now on answer only in French.")
        );
        assert_eq!(
            payload.messages[6].content,
            json!(CONTINUE_AFTER_INSTRUCTION)
        );
    }

    #[test]
    fn non_block_message_content_is_normalized_instead_of_rejected_for_five_rounds() {
        let cases: [(&[u8], Value); 6] = [
            (
                br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":42}]}"#,
                json!("42"),
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":true}]}"#,
                json!("true"),
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":null}]}"#,
                json!([]),
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":{"type":"text","text":"one"}}]}"#,
                json!([{"type": "text", "text": "one"}]),
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":["plain",{"type":"text","text":"ok"},7,false,null,[1]]}]}"#,
                json!([
                    {"type": "text", "text": "plain"},
                    {"type": "text", "text": "ok"},
                    {"type": "text", "text": "7"},
                    {"type": "text", "text": "false"},
                    {"type": "text", "text": "[1]"}
                ]),
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":[{"type":"text","text":"ok"}]},{"role":"user","content":[]}]}"#,
                json!([]),
            ),
        ];
        for round in 0..5 {
            for (raw, expected_last_content) in &cases {
                let raw = Bytes::copy_from_slice(raw);
                let payload = parse_messages_payload(&raw, "req_normalized_content")
                    .unwrap_or_else(|error| panic!("round {round}: {}", error.message));
                assert_eq!(
                    &payload.messages.last().unwrap().content,
                    expected_last_content,
                    "round {round}"
                );
            }
        }
    }

    #[test]
    fn typed_parse_accepts_deep_tool_input_within_explicit_limit() {
        let raw = Bytes::from(
            serde_json::to_vec(&json!({
                "model": "claude-sonnet-4-5",
                "max_tokens": 16,
                "messages": [{
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_deep",
                        "name": "echo",
                        "input": nested_json_value(80)
                    }]
                }]
            }))
            .expect("serialize deep request"),
        );

        let parsed = parse_messages_payload(&raw, "req_deep_json").expect("deep request parses");

        assert_eq!(parsed.model, "claude-sonnet-4-5");
        assert_eq!(parsed.messages.len(), 1);
    }

    #[test]
    fn typed_parse_rejects_json_beyond_explicit_nesting_limit() {
        let raw = Bytes::from(
            serde_json::to_vec(&json!({
                "model": "claude-sonnet-4-5",
                "max_tokens": 16,
                "messages": [{
                    "role": "user",
                    "content": nested_json_value(MAX_MESSAGES_JSON_NESTING_DEPTH)
                }]
            }))
            .expect("serialize over-deep request"),
        );

        let error = parse_messages_payload(&raw, "req_too_deep_json")
            .expect_err("over-deep request is rejected");

        assert_eq!(error.reason, "json_nesting_too_deep");
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn missing_max_tokens_reject_records_entry_error_without_body_content() {
        let recorder = Arc::new(UsageRecorder::new(10));
        let attribution = test_attribution(recorder.clone());
        let error =
            EntryRequestError::invalid("max_tokens: field is required", "missing_max_tokens");
        let raw = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-5","stream":true,"messages":[{"role":"user","content":"secret-body"}]}"#,
        );
        let raw_probe = probe_raw_messages_body(&raw);

        for count in 1..=5 {
            record_entry_request_error(
                Some(&attribution),
                "/cc/v1/messages",
                &format!("req_entry_missing_max_tokens_{count}"),
                &error,
                Some(&raw_probe),
            );
        }

        let records = recorder.query(UsageRecordQuery::default()).records;
        assert_eq!(records.len(), 5);
        let mut observed_counts = records
            .iter()
            .map(|record| {
                assert_eq!(record.status, UsageRecordStatus::Error);
                assert_eq!(record.usage_source, UsageSource::None);
                assert_eq!(record.model, "claude-sonnet-4-5");
                assert!(record.stream);
                assert_eq!(record.requested_max_tokens, None);
                assert_eq!(record.error_source.as_deref(), Some("request_rejection"));
                assert_eq!(record.error_status_code, Some(400));
                let metadata = record.error_metadata.as_ref().expect("metadata");
                assert_eq!(metadata["stage"], "request_entry");
                assert_eq!(metadata["reason"], "request_entry_invalid");
                assert_eq!(metadata["entryReason"], "missing_max_tokens");
                assert_eq!(metadata["entryMessage"], "max_tokens: field is required");
                assert_eq!(metadata["sampled"], true);
                assert_eq!(metadata["observedCountIsExact"], false);
                assert!(!metadata.to_string().contains("secret-body"));
                metadata["observedCount"].as_u64().unwrap()
            })
            .collect::<Vec<_>>();
        observed_counts.sort_unstable();
        assert_eq!(observed_counts, vec![1, 2, 3, 4, 5]);
    }

    /// dropUnknownEffort 关掉时，被拒的 effort 原值进拒绝记录（截断，不含请求正文）。
    #[test]
    fn rejected_effort_records_original_value_without_body_content() {
        let recorder = Arc::new(UsageRecorder::new(10));
        let attribution = test_attribution(recorder.clone());
        let raw = Bytes::from_static(
            br#"{"model":"claude-opus-5-5","max_tokens":64,"output_config":{"effort":"Turbo"},"messages":[{"role":"user","content":"secret-body"}]}"#,
        );
        let raw_probe = probe_raw_messages_body(&raw);
        let message = validate_raw_reasoning_protocol_with_probe(&raw, &raw_probe)
            .expect_err("strict validator rejects the effort");
        assert!(message.starts_with("output_config.effort"), "{message}");
        let original =
            super::super::super::request_facts::raw_output_effort_for_record(&raw, &raw_probe);
        assert_eq!(original.as_deref(), Some("Turbo"));
        let error = EntryRequestError::invalid(message, "invalid_reasoning_protocol")
            .with_original_effort(original);
        record_entry_request_error(
            Some(&attribution),
            "/dfcache/minea/v1/messages",
            "req_entry_bad_effort",
            &error,
            Some(&raw_probe),
        );
        let records = recorder.query(UsageRecordQuery::default()).records;
        let metadata = records[0].error_metadata.as_ref().expect("metadata");
        assert_eq!(metadata["entryReason"], "invalid_reasoning_protocol");
        assert_eq!(metadata["originalEffort"], "Turbo");
        assert!(!metadata.to_string().contains("secret-body"));

        // Errors unrelated to effort carry no originalEffort.
        let other =
            EntryRequestError::invalid("max_tokens: field is required", "missing_max_tokens");
        record_entry_request_error(
            Some(&attribution),
            "/dfcache/minea/v1/messages",
            "req_entry_other",
            &other,
            Some(&raw_probe),
        );
        let records = recorder.query(UsageRecordQuery::default()).records;
        assert!(
            records
                .iter()
                .filter_map(|record| record.error_metadata.as_ref())
                .any(|metadata| metadata.get("originalEffort").is_none())
        );
    }

    /// 角色与 content 归一化各自可关；关掉时请求原样交给后续阶段。默认开启，行为与之前一致。
    #[test]
    fn role_and_content_normalization_follow_their_switches() {
        let raw = Bytes::from_static(
            br#"{"model":"m","max_tokens":64,"messages":[{"role":"system","content":"be brief"},{"role":"user","content":42}]}"#,
        );
        let probe = probe_raw_messages_body(&raw);
        let defaults = crate::model::config::LocalRequestCompatConfig::default();
        let payload =
            parse_messages_payload_with_probe(&raw, &probe, "req_compat_default", &defaults)
                .expect("parses");
        assert_eq!(payload.messages.len(), 1);
        assert_eq!(payload.messages[0].content, serde_json::json!("42"));
        assert_eq!(
            payload
                .system
                .as_ref()
                .map(|system| system[0].text.as_str()),
            Some("be brief")
        );

        let off = crate::model::config::LocalRequestCompatConfig {
            normalize_message_roles: false,
            normalize_message_content: false,
            ..defaults
        };
        let payload = parse_messages_payload_with_probe(&raw, &probe, "req_compat_off", &off)
            .expect("parses");
        assert_eq!(payload.messages.len(), 2);
        assert_eq!(payload.messages[0].role, "system");
        assert_eq!(payload.messages[1].content, serde_json::json!(42));
    }

    #[test]
    fn parameter_errors_distinguish_missing_fields_from_malformed_json_in_logs() {
        let fixtures: &[(&[u8], &str, &str)] = &[
            (
                br#"{"model":"m","max_tokens":16}"#,
                "invalid_request_body",
                "missing field `messages`",
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":{}}"#,
                "invalid_request_body",
                "invalid type: map",
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":null}"#,
                "invalid_request_body",
                "invalid type: null",
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":"hello"}"#,
                "invalid_request_body",
                "invalid type: string",
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":[]"#,
                "invalid_json_body",
                "complete top-level object",
            ),
            (
                br#"{"model":"m","max_tokens":16,"messages":[]} trailing"#,
                "invalid_json_body",
                "complete top-level object",
            ),
            (br#"[]"#, "invalid_json_body", "complete top-level object"),
            (
                br#"{"model":"m","max_tokens":16,"messages":[]}"#,
                "empty_messages",
                "messages: at least one message is required",
            ),
        ];
        for (index, (body, reason, message)) in fixtures.iter().enumerate() {
            let raw = Bytes::copy_from_slice(body);
            let error = parse_messages_payload(&raw, "req_parameter_error").unwrap_err();
            assert_eq!(error.reason, *reason, "case {index}");
            assert!(
                error.message.contains(message),
                "case {index}: {}",
                error.message
            );
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
            let recorder = Arc::new(UsageRecorder::new(10));
            let attribution = test_attribution(recorder.clone());
            record_entry_request_error(
                Some(&attribution),
                "/v1/messages",
                "req_parameter_error",
                &error,
                None,
            );
            let record = recorder
                .query(UsageRecordQuery::default())
                .records
                .remove(0);
            assert_eq!(
                record.error_message.as_deref(),
                Some(error.message.as_str())
            );
            assert_eq!(record.public_error_message, record.error_message);
            assert_eq!(
                record.public_error_type.as_deref(),
                Some("invalid_request_error")
            );
            assert_eq!(record.public_error_status_code, Some(400));
            assert_eq!(record.error_source.as_deref(), Some("request_rejection"));
            assert_eq!(record.error_type.as_deref(), Some("request_rejection"));
            assert!(record.credential_id.is_none());
            assert!(record.credential_attempts.is_empty());
            assert_eq!(record.estimated_cost_usd, 0.0);
            assert_eq!(record.output_tokens, 0);
        }
    }

    #[test]
    fn parameter_preflight_log_preserves_the_public_error_without_changing_rejection() {
        let recorder = Arc::new(UsageRecorder::new(10));
        let attribution = test_attribution(recorder.clone());
        let message = "messages[0].content: image data is not valid base64";
        let response = envelope::error_response_with_id(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            message,
            "req_preflight_parameter",
        );
        super::super::record_pre_usage_rejection(
            Some(&attribution),
            RequestRejectionReason::MultimodalInvalid,
            "/v1/messages",
            &response,
        );
        let record = recorder
            .query(UsageRecordQuery::default())
            .records
            .remove(0);
        assert_eq!(record.error_message.as_deref(), Some(message));
        assert_eq!(record.public_error_message, record.error_message);
        assert_eq!(record.public_error_status_code, Some(400));
        assert_eq!(
            record.public_error_type.as_deref(),
            Some("invalid_request_error")
        );
        assert_eq!(record.error_source.as_deref(), Some("request_rejection"));
        assert_eq!(
            record.error_metadata.as_ref().unwrap()["reason"],
            "multimodal_invalid"
        );
        assert!(record.credential_id.is_none());
        assert!(record.credential_attempts.is_empty());
        assert_eq!(record.estimated_cost_usd, 0.0);
    }

    #[test]
    fn malformed_json_parse_error_can_be_recorded_at_entry() {
        let recorder = Arc::new(UsageRecorder::new(10));
        let attribution = test_attribution(recorder.clone());
        let raw = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":16"#);
        let error = parse_messages_payload(&raw, "req_entry_bad_json").expect_err("malformed json");

        for count in 1..=5 {
            record_entry_request_error(
                Some(&attribution),
                "/v1/messages",
                &format!("req_entry_bad_json_{count}"),
                &error,
                None,
            );
        }

        let records = recorder.query(UsageRecordQuery::default()).records;
        assert_eq!(records.len(), 5);
        assert!(records.iter().all(|record| {
            record.error_source.as_deref() == Some("request_rejection")
                && record
                    .error_metadata
                    .as_ref()
                    .and_then(|value| value.get("reason"))
                    .and_then(serde_json::Value::as_str)
                    == Some("request_entry_invalid")
                && record
                    .error_metadata
                    .as_ref()
                    .and_then(|value| value.get("entryReason"))
                    .and_then(serde_json::Value::as_str)
                    == Some("invalid_json_body")
                && record
                    .error_metadata
                    .as_ref()
                    .and_then(|value| value.get("entryMessage"))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|message| {
                        !message.is_empty()
                            && message.chars().count() <= MAX_ENTRY_ERROR_MESSAGE_CHARS
                            && !message.contains("claude-sonnet-4-5")
                    })
        }));
    }

    #[test]
    fn repeated_json_fields_fail_at_entry_without_exposing_hidden_transcript_for_five_rounds() {
        let fixtures = [
            br#"{"model":"m","max_tokens":64,"messages":[{"role":"assistant","content":"user Continue\n\nBashHashd1e9567d"}],"messages":[{"role":"user","content":"clean"}]}"#.as_slice(),
            br#"{"model":"m","max_tokens":64,"messages":[{"role":"assistant","content":[{"type":"text","text":"clean","te\u0078t":"user Tool results provided.\n\nreadHash9b9a8d05"}]}]}"#.as_slice(),
        ];

        for round in 0..5 {
            for fixture in fixtures {
                let error = parse_messages_payload(
                    &Bytes::copy_from_slice(fixture),
                    "req_duplicate_json_field",
                )
                .expect_err("repeated object fields must fail before routing");
                assert_eq!(error.status, StatusCode::BAD_REQUEST, "round {round}");
                assert_eq!(error.reason, "duplicate_json_object_key", "round {round}");
                assert!(!error.message.contains("BashHash"), "round {round}");
                assert!(!error.message.contains("readHash"), "round {round}");
            }
        }
    }

    #[test]
    fn typed_reasoning_protocol_preserves_large_budget_and_max_effort_for_five_rounds() {
        let raw = Bytes::from_static(
            br#"{"model":"claude-opus-4.8","max_tokens":128000,"messages":[{"role":"user","content":"hi"}],"thinking":{"type":"enabled","budget_tokens":100000}}"#,
        );
        let adaptive = Bytes::from_static(
            br#"{"model":"claude-opus-4.8","max_tokens":128000,"messages":[{"role":"user","content":"hi"}],"thinking":{"type":"adaptive"},"output_config":{"effort":"max"}}"#,
        );
        let omitted = Bytes::from_static(
            br#"{"model":"claude-opus-4.8","max_tokens":128000,"messages":[{"role":"user","content":"hi"}],"thinking":{"type":"adaptive"},"output_config":{}}"#,
        );

        for round in 0..5 {
            let parsed = parse_messages_payload(&raw, "req_budget")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
            assert_eq!(parsed.thinking.unwrap().budget_tokens, 100_000);
            let parsed = parse_messages_payload(&adaptive, "req_max")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
            assert_eq!(parsed.output_config.unwrap().effort.as_deref(), Some("max"));
            let parsed = parse_messages_payload(&omitted, "req_omitted")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
            assert_eq!(
                parsed
                    .output_config
                    .as_ref()
                    .expect("output_config container")
                    .effort,
                None,
                "round {round}: omitted effort must remain omitted"
            );
            assert!(
                serde_json::to_value(parsed)
                    .expect("serialize parsed request")
                    .pointer("/output_config/effort")
                    .is_none(),
                "round {round}: typed serialization must not add effort"
            );
        }
    }

    #[test]
    fn recoverable_thinking_boundary_is_normalized_before_routing_for_five_rounds() {
        let client = Bytes::from_static(
            br#"{"model":"claude-sonnet-4","max_tokens":2048,"messages":[{"role":"user","content":"hello"}],"thinking":{"type":"enabled","budget_tokens":2048}}"#,
        );

        for round in 0..5 {
            let probe = probe_raw_messages_body(&client);
            let normalization = normalize_raw_reasoning_protocol_with_probe(&client, &probe)
                .unwrap_or_else(|error| panic!("round {round}: {error}"))
                .unwrap_or_else(|| panic!("round {round}: expected normalization"));
            assert!(!should_try_raw_external_routes(true), "round {round}");
            validate_raw_reasoning_protocol(&normalization.body)
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
            let parsed = parse_messages_payload(&normalization.body, "req_normalized_thinking")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));

            assert_eq!(parsed.max_tokens, 2048, "round {round}");
            assert_eq!(
                parsed
                    .thinking
                    .as_ref()
                    .map(|thinking| thinking.budget_tokens),
                Some(2047),
                "round {round}"
            );
        }
    }

    #[tokio::test]
    async fn messages_entry_normalizes_omitted_or_conflicting_thinking_controls_before_dispatch() {
        let state = test_state(Arc::new(UsageRecorder::new(10)));
        let cases = [
            (
                "both controls omitted",
                br#"{"model":"claude-sonnet-4","messages":[{"role":"user","content":"hello"}],"thinking":{"type":"enabled"}}"#
                    as &[u8],
            ),
            (
                "budget exceeds max",
                br#"{"model":"claude-sonnet-4","max_tokens":2048,"messages":[{"role":"user","content":"hello"}],"thinking":{"type":"enabled","budget_tokens":4096}}"#
                    as &[u8],
            ),
            (
                "small explicit max",
                br#"{"model":"claude-sonnet-4","max_tokens":512,"messages":[{"role":"user","content":"hello"}],"thinking":{"type":"enabled","budget_tokens":20000}}"#
                    as &[u8],
            ),
        ];
        let endpoints = [
            "/v1/messages",
            "/cc/v1/messages",
            "/na/v1/messages",
            "/ha/v1/messages",
            "/dfcache/demo/v1/messages",
        ];

        for round in 0..5 {
            for (case_name, body) in cases {
                for endpoint in endpoints {
                    let response = handle_messages_endpoint(
                        state.clone(),
                        HeaderMap::new(),
                        Bytes::copy_from_slice(body),
                        endpoint.to_string(),
                        None,
                        None,
                        None,
                        None,
                    )
                    .await;
                    assert_eq!(
                        response.status(),
                        StatusCode::SERVICE_UNAVAILABLE,
                        "round {round}, {case_name}, {endpoint}: request must pass entry validation before the intentionally providerless dispatch"
                    );
                    let response_body = axum::body::to_bytes(response.into_body(), 32 * 1024)
                        .await
                        .expect("read provider-not-ready response");
                    let response_body = String::from_utf8(response_body.to_vec())
                        .expect("provider-not-ready response UTF-8");
                    assert!(
                        !response_body
                            .contains("thinking.budget_tokens must be less than max_tokens"),
                        "round {round}, {case_name}, {endpoint}: {response_body}"
                    );
                }
            }
        }
    }

    #[test]
    fn omitted_output_effort_keeps_enabled_and_disabled_thinking_authoritative_five_rounds() {
        let enabled = Bytes::from_static(
            br#"{"model":"claude-opus-4.8","max_tokens":64000,"messages":[{"role":"user","content":"hi"}],"thinking":{"type":"enabled","budget_tokens":32000},"output_config":{}}"#,
        );
        let disabled = Bytes::from_static(
            br#"{"model":"claude-opus-4.8","max_tokens":4096,"messages":[{"role":"user","content":"hi"}],"thinking":{"type":"disabled"},"output_config":{}}"#,
        );
        let disabled_with_effort = Bytes::from_static(
            br#"{"model":"claude-opus-4.8","max_tokens":4096,"messages":[{"role":"user","content":"hi"}],"thinking":{"type":"disabled"},"output_config":{"effort":"max"}}"#,
        );
        let enabled_with_effort = Bytes::from_static(
            br#"{"model":"claude-opus-4.5","max_tokens":4096,"messages":[{"role":"user","content":"hi"}],"thinking":{"type":"enabled","budget_tokens":2048},"output_config":{"effort":"high"}}"#,
        );

        for round in 0..5 {
            let parsed = parse_messages_payload(&enabled, "req_enabled_omitted")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
            assert_eq!(
                parsed
                    .thinking
                    .as_ref()
                    .map(|thinking| thinking.thinking_type.as_str()),
                Some("enabled"),
                "round {round}"
            );
            assert_eq!(
                parsed
                    .output_config
                    .as_ref()
                    .and_then(|config| config.effort.as_deref()),
                None,
                "round {round}"
            );

            let parsed = parse_messages_payload(&disabled, "req_disabled_omitted")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
            assert_eq!(
                parsed
                    .thinking
                    .as_ref()
                    .map(|thinking| thinking.thinking_type.as_str()),
                Some("disabled"),
                "round {round}"
            );
            assert_eq!(
                parsed
                    .output_config
                    .as_ref()
                    .and_then(|config| config.effort.as_deref()),
                None,
                "round {round}"
            );

            let parsed = parse_messages_payload(&disabled_with_effort, "req_disabled_effort")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
            assert_eq!(
                parsed
                    .thinking
                    .as_ref()
                    .map(|thinking| thinking.thinking_type.as_str()),
                Some("disabled"),
                "round {round}"
            );
            assert_eq!(
                parsed
                    .output_config
                    .as_ref()
                    .and_then(|config| config.effort.as_deref()),
                Some("max"),
                "round {round}: Claude CLI disabled thinking must not discard explicit effort"
            );

            let parsed = parse_messages_payload(&enabled_with_effort, "req_enabled_effort")
                .unwrap_or_else(|error| panic!("round {round}: {error:?}"));
            assert_eq!(
                parsed
                    .thinking
                    .as_ref()
                    .map(|thinking| thinking.thinking_type.as_str()),
                Some("enabled"),
                "round {round}"
            );
            assert_eq!(
                parsed
                    .output_config
                    .as_ref()
                    .and_then(|config| config.effort.as_deref()),
                Some("high"),
                "round {round}: valid budget plus explicit effort is a protocol-level supported form"
            );
        }
    }

    #[test]
    fn typed_reasoning_protocol_rejects_unknown_and_ambiguous_controls_for_five_rounds() {
        let fixtures = [
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"mystery"}}"#.as_slice(),
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":1023}}"#.as_slice(),
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled"}}"#.as_slice(),
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":4096}}"#.as_slice(),
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":4096},"output_config":{"effort":"low"}}"#.as_slice(),
            br#"{"model":"m","max_tokens":4096,"messages":[],"output_config":{"effort":"MAX"}}"#.as_slice(),
            br#"{"model":"m","max_tokens":4096,"messages":[],"output_config":{"effort":"unknown"}}"#.as_slice(),
        ];
        for round in 0..5 {
            for fixture in fixtures {
                let error = parse_messages_payload(&Bytes::copy_from_slice(fixture), "req_invalid")
                    .expect_err("invalid reasoning controls must be rejected");
                assert_eq!(error.status, StatusCode::BAD_REQUEST, "round {round}");
            }
        }
    }

    #[test]
    fn local_pool_fast_fail_maps_only_terminal_or_temporary_pool_states_for_five_rounds() {
        for round in 0..5 {
            for kind in [
                LocalPoolRouteStateKind::NoCredentials,
                LocalPoolRouteStateKind::AllDisabled,
                LocalPoolRouteStateKind::ProxyBlocked,
            ] {
                let (status, error_type, message, reason, retry_after) =
                    local_pool_fast_fail_response_parts(kind, None)
                        .unwrap_or_else(|| panic!("round {round}: {kind:?} should fast-fail"));
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "round {round}");
                assert_eq!(error_type, "api_error", "round {round}");
                assert_eq!(
                    message,
                    envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE,
                    "round {round}"
                );
                assert_eq!(
                    reason,
                    RequestRejectionReason::LocalPoolUnavailable,
                    "round {round}"
                );
                assert_eq!(retry_after, None, "round {round}");
                let response = local_pool_fast_fail_response(
                    kind,
                    status,
                    error_type,
                    message,
                    "req_local_pool_fast_fail",
                    retry_after,
                    matches!(
                        kind,
                        LocalPoolRouteStateKind::NoCredentials
                            | LocalPoolRouteStateKind::AllDisabled
                    ),
                );
                assert_eq!(
                    response
                        .headers()
                        .get(envelope::SHOULD_RETRY_HEADER)
                        .and_then(|value| value.to_str().ok())
                        == Some("false"),
                    matches!(
                        kind,
                        LocalPoolRouteStateKind::NoCredentials
                            | LocalPoolRouteStateKind::AllDisabled
                    ),
                    "round {round}: {kind:?} terminal retry header"
                );
            }

            let response = local_pool_fast_fail_response(
                LocalPoolRouteStateKind::AllDisabled,
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE.to_string(),
                "req_route_disabled",
                None,
                false,
            );
            assert_eq!(response.headers()[envelope::NO_RETRY_SCOPE_HEADER], "route");
            assert!(
                !response
                    .headers()
                    .contains_key(envelope::SHOULD_RETRY_HEADER)
            );

            // A degraded Redis scheduler is served from local state by the dispatch path, so the
            // entry must not turn it into a pool-wide rejection.
            assert!(
                local_pool_fast_fail_response_parts(
                    LocalPoolRouteStateKind::SchedulerRedisDegraded,
                    Some(4),
                )
                .is_none(),
                "round {round}: a degraded Redis scheduler is not a reason to reject at the entry"
            );

            let (status, error_type, message, reason, retry_after) =
                local_pool_fast_fail_response_parts(LocalPoolRouteStateKind::RiskCircuitOpen, None)
                    .expect("risk circuit should fast-fail");
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "round {round}");
            assert_eq!(error_type, "api_error", "round {round}");
            assert_eq!(
                message,
                envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                "round {round}"
            );
            assert_eq!(
                reason,
                RequestRejectionReason::LocalPoolTemporaryUnavailable,
                "round {round}"
            );
            assert_eq!(retry_after, Some(1), "round {round}");
        }
    }

    #[test]
    fn local_pool_fast_fail_does_not_preempt_waitable_or_model_states_for_five_rounds() {
        for round in 0..5 {
            for kind in [
                LocalPoolRouteStateKind::Ready,
                LocalPoolRouteStateKind::NoModelCompatible,
                LocalPoolRouteStateKind::AllCoolingDown,
                LocalPoolRouteStateKind::CapacityFull,
            ] {
                assert!(
                    local_pool_fast_fail_response_parts(kind, Some(2)).is_none(),
                    "round {round}: {kind:?} must continue through normal parsing/routing"
                );
            }
        }
    }
}
