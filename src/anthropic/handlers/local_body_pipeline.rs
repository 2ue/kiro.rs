use super::*;
use crate::anthropic::body_capabilities::{BodyStageState, LocalKiroBodyPlan};
use crate::anthropic::language_preference::{
    ClientLanguagePreference, detect_client_language_preference,
};
use crate::anthropic::payload_guard::sanitize_anthropic_messages_for_external_forwarding;
use crate::anthropic::tool_schema_keys::ToolSchemaKeyMap;
use crate::anthropic::tool_use_policy::{FilteredToolRetryRepair, ResponseToolPolicy};
use crate::model::config::PayloadShapingConfig;

pub(super) struct PreparedLocalKiroBody {
    pub(super) request_body: String,
    pub(super) kiro_request: KiroRequest,
    pub(super) conversation_id: String,
    pub(super) input_tokens: i32,
    pub(super) payload_breakdown: Option<PayloadByteBreakdown>,
    pub(super) payload_guard_report: Option<PayloadGuardReport>,
    pub(super) payload_guard_elapsed: Option<Duration>,
    pub(super) thinking_enabled: bool,
    pub(super) tool_name_map: HashMap<String, String>,
    pub(super) tool_schema_key_map: ToolSchemaKeyMap,
    pub(super) known_tool_names: HashSet<String>,
    pub(super) response_tool_policy: ResponseToolPolicy,
    pub(super) initial_tool_history_repair: Option<FilteredToolRetryRepair>,
    pub(super) warnings_header: Option<String>,
    pub(super) extract_xml_thinking: bool,
    pub(super) too_long_retry: Option<PayloadTooLongRetryRequest>,
    pub(super) cache_point_retry: Option<CachePointRetryRequest>,
    /// 本次请求实际注入的项，按注入顺序。
    pub(super) applied_injections: Vec<crate::model::config::InjectionId>,
}

/// Forced model mapping: what the server needs to fit the request again with a smaller budget and
/// convert it once more, after the upstream still rejected the fitted request as too long. Only
/// kept for requests near their budget.
pub(super) struct ForcedRefit {
    /// The fitted request as it was converted.
    payload: MessagesRequest,
    converter_options: ConverterOptions,
    model_resolution: ModelResolution,
    pub(super) guard_config: PayloadGuardConfig,
    fit: crate::anthropic::forced_backoff::ForcedFit,
    backoff: crate::model::forced_model_mapping::ForcedContextBackoffConfig,
}

impl ForcedRefit {
    fn for_request(
        payload: &MessagesRequest,
        converter_options: &ConverterOptions,
        model_resolution: &ModelResolution,
        guard_config: PayloadGuardConfig,
        runtime_config: &RequestRuntimeConfig,
        endpoint: &str,
    ) -> Option<Arc<Self>> {
        let fit = model_resolution
            .forced
            .as_ref()?
            .fit
            .as_ref()
            .filter(|fit| fit.near_budget())?;
        let backoff = runtime_config
            .forced_model_mapping_for(endpoint)?
            .context_backoff
            .clone();
        Some(Arc::new(Self {
            payload: payload.clone(),
            converter_options: converter_options.clone(),
            model_resolution: model_resolution.clone(),
            guard_config,
            fit: fit.clone(),
            backoff,
        }))
    }

    /// Fits the request into `budget × retryBudgetRatio` and converts it again. The smaller
    /// scale is remembered for the conversation first, so its next requests start from it even
    /// when this retry fails.
    pub(super) fn rebuild(&self, request_id: &str, endpoint: &str) -> Result<KiroRequest, String> {
        use crate::anthropic::forced_backoff;
        let budget = forced_backoff::retry_budget(self.fit.budget_tokens, &self.backoff);
        if let Some(key) = self.fit.conversation_key.clone() {
            forced_backoff::remember_budget_scale(
                key,
                budget as f64 / self.fit.base_budget_tokens.max(1) as f64,
            );
        }
        let mut payload = self.payload.clone();
        let report = forced_backoff::fit_to_budget(&mut payload, budget, &self.backoff);
        tracing::warn!(
            request_id,
            endpoint,
            previous_budget_tokens = self.fit.budget_tokens,
            budget_tokens = budget,
            original_tokens = report.original_tokens,
            final_tokens = report.final_tokens,
            compressed_tools = report.compressed_tools,
            removed_thinking_blocks = report.removed_thinking_blocks,
            cleared_tool_results = report.cleared_tool_results,
            removed_messages = report.removed_messages,
            truncated_blocks = report.truncated_blocks,
            remembered_for_conversation = self.fit.conversation_key.is_some(),
            "forced model mapping: upstream rejected the request as too long, re-fitting it to a smaller budget"
        );
        let conversion = convert_request_with_resolved_model(
            &payload,
            self.converter_options.clone(),
            &self.model_resolution,
        )
        .map_err(|error| conversion_error_public_message(&error))?;
        Ok(KiroRequest {
            conversation_state: conversion.conversation_state,
            profile_arn: None,
            additional_model_request_fields: conversion.additional_model_request_fields,
            tool_cache_point_insert_after: conversion.tool_cache_point_insert_after,
            cache_point_plan_recording_enabled: conversion.cache_point_plan_recording_enabled,
        })
    }
}

pub(super) struct LocalBodyPrepareError {
    pub(super) response: Response,
    pub(super) error_metadata: serde_json::Value,
}

impl LocalBodyPrepareError {
    fn conversion(error: &ConversionError) -> Self {
        Self {
            response: conversion_error_response(error),
            error_metadata: serde_json::json!({
                "localBodyPrepareKind": "conversion_error",
                "localBodyPrepareCategory": conversion_error_category(error),
                "localBodyPrepareDiagnostic": bounded_diagnostic_text(conversion_error_public_message(error)),
            }),
        }
    }

    fn payload_guard(error: PayloadGuardError) -> Self {
        let kind = payload_guard_error_kind(&error);
        Self {
            response: payload_guard_error_response(error),
            error_metadata: serde_json::json!({
                "localBodyPrepareKind": "payload_guard_error",
                "localBodyPrepareCategory": kind,
                "localBodyPrepareDiagnostic": kind,
            }),
        }
    }
}

fn conversion_error_category(error: &ConversionError) -> &'static str {
    match error {
        ConversionError::UnsupportedModel(_) => "unsupported_model",
        ConversionError::EmptyMessages => "empty_messages",
        ConversionError::MissingUserMessage => "missing_user_message",
        ConversionError::UnsupportedContent(message) => {
            if message.starts_with("unsupported image media_type:") {
                "unsupported_image_media_type"
            } else if message.starts_with("invalid image data for media_type:") {
                "invalid_image_data"
            } else if message.starts_with("Image data cannot be empty.") {
                "empty_image_data"
            } else if message.starts_with("remote image URL sources are not supported") {
                "remote_image_url"
            } else if message.contains("image") {
                "image_content"
            } else {
                "unsupported_content"
            }
        }
    }
}

fn should_retry_local_conversion_after_reasoning_shaping(error: &ConversionError) -> bool {
    let ConversionError::UnsupportedContent(message) = error else {
        return false;
    };
    matches!(
        message.as_str(),
        "consecutive assistant messages contain multiple native reasoning blocks and cannot be merged losslessly"
            | "assistant history contains multiple or mixed native reasoning blocks; only one reasoning block per assistant message is supported"
            | "assistant history mixes native signed/redacted reasoning with unsigned thinking and cannot be represented losslessly"
    )
}

fn local_reasoning_fallback_shaping_config(
    mut shaping: PayloadShapingConfig,
) -> PayloadShapingConfig {
    shaping.enabled = true;
    shaping.discard_historical_thinking = true;
    shaping
}

fn conversion_error_public_message(error: &ConversionError) -> String {
    match error {
        ConversionError::UnsupportedModel(model) => {
            format!("The requested model is not available: {}", model)
        }
        ConversionError::EmptyMessages => "messages: at least one message is required".to_string(),
        ConversionError::MissingUserMessage => {
            "messages: at least one user message is required".to_string()
        }
        ConversionError::UnsupportedContent(message) => message.clone(),
    }
}

fn payload_guard_error_kind(error: &PayloadGuardError) -> &'static str {
    match error {
        PayloadGuardError::Serialize(_) => "serialize",
        PayloadGuardError::OversizedImage { .. } => "oversized_image",
        PayloadGuardError::ToolPairingInvariant { .. } => "tool_pairing_invariant",
    }
}

fn bounded_diagnostic_text(value: String) -> String {
    const MAX_DIAGNOSTIC_CHARS: usize = 256;
    let mut sanitized = String::with_capacity(value.len().min(MAX_DIAGNOSTIC_CHARS));
    for (chars, ch) in value.chars().enumerate() {
        if chars >= MAX_DIAGNOSTIC_CHARS {
            sanitized.push_str("...");
            return sanitized;
        }
        if ch.is_control() {
            sanitized.push(' ');
        } else {
            sanitized.push(ch);
        }
    }
    sanitized
}

/// 超过该大小的请求体在转换、PDF 抽取和 payload guard 反复序列化上会占用可观的 CPU 时间。
/// 小请求保持原路径，避免 `block_in_place` 移交 worker 的额外开销。
const CPU_HEAVY_BODY_BYTES: usize = 256 * 1024;

/// 本地 body 准备是纯同步 CPU 工作；大请求或带 document 块（可能触发 PDF 抽取）的请求在
/// 多线程运行时里用 `block_in_place` 执行，让当前 worker 上排队的其他任务（含 SSE keepalive）
/// 迁移到其他线程继续运行。current_thread 运行时（以及无运行时）不支持 `block_in_place`，
/// 直接同步执行。
pub(super) fn run_cpu_heavy_in_place<T>(
    body_bytes: usize,
    has_documents: bool,
    work: impl FnOnce() -> T,
) -> T {
    if body_bytes < CPU_HEAVY_BODY_BYTES && !has_documents {
        return work();
    }
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

/// 请求里是否带 document 块。PDF 抽取只发生在 document 块上，单个 PDF 抽取可能耗时数百毫秒，
/// 即使请求体不大也不应占用 tokio worker。
pub(super) fn payload_has_documents(payload: &MessagesRequest) -> bool {
    payload
        .messages
        .iter()
        .any(|message| match &message.content {
            serde_json::Value::Array(blocks) => blocks.iter().any(|block| {
                block.get("type").and_then(serde_json::Value::as_str) == Some("document")
            }),
            _ => false,
        })
}

/// 每轮语言提醒开启时才识别语言偏好（识别要扫描整段对话）。
fn language_turn_reminder_for_payload(
    injections: &crate::model::config::ResolvedInjections,
    payload: &MessagesRequest,
) -> Option<ClientLanguagePreference> {
    injections
        .allows(crate::model::config::InjectionId::LanguageTurnReminder)
        .then(|| detect_client_language_preference(payload))
}

/// 本次请求实际注入的项：写进 system 的项由 handler 在转换前加好，这里按 marker 识别；
/// 其余由转换器记录。
pub(super) fn applied_prompt_injections(
    payload: &MessagesRequest,
    injections: &crate::model::config::ResolvedInjections,
    converted: &[crate::model::config::InjectionId],
) -> Vec<crate::model::config::InjectionId> {
    use crate::model::config::InjectionId;
    use crate::model::prompt_injection::TextKey;
    use crate::model::prompt_injection::catalog::{IDENTITY_PROMPT_MARKER, PROMPT_STEERING_MARKER};
    let system = payload.system.as_deref().unwrap_or_default();
    let block = |marker: &str| system.iter().find(|block| block.text.contains(marker));
    let mut applied = Vec::new();
    if block(IDENTITY_PROMPT_MARKER).is_some() && injections.allows(InjectionId::IdentityPrompt) {
        applied.push(InjectionId::IdentityPrompt);
    }
    if let Some(steering) = block(PROMPT_STEERING_MARKER) {
        for (id, key) in [
            (InjectionId::LanguageConstraint, TextKey::LanguageConstraint),
            (InjectionId::TaskQuality, TextKey::TaskQuality),
            (InjectionId::Custom, TextKey::Custom),
        ] {
            let text = injections.text(key).trim();
            if injections.allows(id) && !text.is_empty() && steering.text.contains(text) {
                applied.push(id);
            }
        }
    }
    applied.extend_from_slice(converted);
    applied
}

fn prompt_injections_log_value(applied: &[crate::model::config::InjectionId]) -> String {
    if applied.is_empty() {
        return "none".to_string();
    }
    applied
        .iter()
        .map(|id| id.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

fn language_reminder_log_value(preference: Option<&ClientLanguagePreference>) -> &'static str {
    match preference {
        Some(ClientLanguagePreference::Explicit(_)) => "explicit",
        Some(ClientLanguagePreference::Detected(_)) => "detected",
        Some(ClientLanguagePreference::FollowUser) => "follow_user",
        None => "off",
    }
}

pub(super) fn prepare(
    endpoint: &str,
    payload: &MessagesRequest,
    runtime_config: &RequestRuntimeConfig,
    cache_route: &ResolvedCacheRoutePolicy,
    model_resolution: &ModelResolution,
    native_reasoning_capability: KiroReasoningCapabilityState,
) -> Result<PreparedLocalKiroBody, LocalBodyPrepareError> {
    let plan = LocalKiroBodyPlan::compatible_with_config(
        runtime_config.initial_payload_guard_config(),
        runtime_config.body_conversion.clone(),
    );
    prepare_with_plan(
        endpoint,
        payload,
        runtime_config,
        cache_route,
        model_resolution,
        native_reasoning_capability,
        plan,
    )
}

pub(super) fn prepare_with_plan(
    endpoint: &str,
    payload: &MessagesRequest,
    runtime_config: &RequestRuntimeConfig,
    cache_route: &ResolvedCacheRoutePolicy,
    model_resolution: &ModelResolution,
    native_reasoning_capability: KiroReasoningCapabilityState,
    plan: LocalKiroBodyPlan,
) -> Result<PreparedLocalKiroBody, LocalBodyPrepareError> {
    let requested_model = model_resolution
        .forced
        .as_ref()
        .map_or(payload.model.as_str(), |forced| {
            forced.display_model.as_str()
        });
    if let Err(message) = super::super::thinking_policy::validate_target(
        requested_model,
        &runtime_config.thinking_policy,
        endpoint,
        model_resolution
            .upstream_model
            .as_deref()
            .unwrap_or(&payload.model),
    ) {
        return Err(LocalBodyPrepareError {
            response: envelope::error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                message,
            ),
            error_metadata: json!({"localBodyPrepareKind":"thinking_policy_unsupported"}),
        });
    }
    debug_assert_eq!(plan.profile.as_str(), "local_credential");
    debug_assert_eq!(plan.conversion, BodyStageState::Enabled);
    // Structured output is served through an internal tool, so every later stage (conversion,
    // retries, token counting) sees the request that is actually sent to Kiro.
    let structured_output = crate::anthropic::structured_output::plan_with_forced_mode(
        payload,
        model_resolution.forced.is_some(),
    );
    let payload = structured_output
        .as_ref()
        .map(|(request, _)| request)
        .unwrap_or(payload);
    let integer_output_payload = integer_output_payload(payload, model_resolution.forced.is_some());
    let payload = integer_output_payload.as_ref().unwrap_or(payload);
    let converter_prompt_cache_mode = prompt_cache_converter_mode_for_policy(&cache_route.policy);
    let discovered_reasoning_capability = matches!(
        &native_reasoning_capability,
        KiroReasoningCapabilityState::Supported(_)
    );
    let injections =
        runtime_config.injections_for(endpoint, crate::model::config::UpstreamKind::Local);
    let force_visible_thinking = should_force_visible_thinking(
        payload,
        runtime_config.route_features_for(endpoint).thinking_trigger,
    ) || (payload.thinking.as_ref().is_some_and(|t| t.is_enabled())
        && runtime_config
            .thinking_policy
            .effective(
                endpoint,
                model_resolution
                    .forced
                    .as_ref()
                    .map_or(payload.model.as_str(), |forced| {
                        forced.display_model.as_str()
                    }),
            )
            .1
            .display
            == crate::model::thinking_policy::ThinkingVisibility::ForceShow);
    // 语言识别必须基于进入转换前的完整 payload，不能使用后续裁剪后的副本。
    let language_turn_reminder = language_turn_reminder_for_payload(&injections, payload);
    let converter_options = ConverterOptions {
        compat_profile: runtime_config.compat_profile,
        conversion: plan.converter,
        prompt_cache_simulation_mode: converter_prompt_cache_mode,
        kiro_cache_point_enabled: cache_route.policy.cache_point.enabled,
        kiro_cache_point_tools_only: cache_route.policy.cache_point.tools_only,
        kiro_cache_point_record_plan: cache_route.policy.cache_point.record_plan,
        force_visible_thinking,
        native_reasoning_capability,
        injections,
        language_turn_reminder: language_turn_reminder.clone(),
        forced: model_resolution.forced.clone(),
    };
    // Historical thinking is discarded before conversion for every request when the configured
    // shaping allows it, matching the external-pool path. The protected tool-continuation
    // assistant keeps its Kiro-native signed reasoning. Without this, the Kiro-layer discard only
    // runs inside the oversize branch, so first sends replay every historical signature and hit
    // avoidable THINKING_SIGNATURE_INVALID retries or single-union merge failures.
    let pre_conversion_shaping = plan.payload_guard.config.shaping;
    let mut pre_shaped_payload = None;
    if plan.payload_guard.config.enabled
        && pre_conversion_shaping.enabled
        && pre_conversion_shaping.discard_historical_thinking
    {
        let mut shaped_payload = payload.clone();
        if sanitize_anthropic_messages_for_external_forwarding(
            &mut shaped_payload,
            pre_conversion_shaping,
        ) {
            tracing::debug!(
                endpoint,
                model = %payload.model,
                upstream_model = ?model_resolution.upstream_model,
                "applied local pre-conversion historical thinking shaping"
            );
            pre_shaped_payload = Some(shaped_payload);
        }
    }
    let conversion_payload = pre_shaped_payload.as_ref().unwrap_or(payload);

    let mut conversion_result = match convert_request_with_resolved_model(
        conversion_payload,
        converter_options.clone(),
        model_resolution,
    ) {
        Ok(result) => result,
        Err(first_error)
            if pre_shaped_payload.is_none()
                && should_retry_local_conversion_after_reasoning_shaping(&first_error) =>
        {
            let mut shaped_payload = payload.clone();
            let fallback_shaping =
                local_reasoning_fallback_shaping_config(plan.payload_guard.config.shaping);
            if sanitize_anthropic_messages_for_external_forwarding(
                &mut shaped_payload,
                fallback_shaping,
            ) {
                tracing::info!(
                    endpoint,
                    model = %payload.model,
                    upstream_model = ?model_resolution.upstream_model,
                    "applied local conversion fallback Anthropic payload shaping"
                );
                match convert_request_with_resolved_model(
                    &shaped_payload,
                    converter_options.clone(),
                    model_resolution,
                ) {
                    Ok(result) => result,
                    Err(_) => return Err(LocalBodyPrepareError::conversion(&first_error)),
                }
            } else {
                return Err(LocalBodyPrepareError::conversion(&first_error));
            }
        }
        Err(error) => {
            return Err(LocalBodyPrepareError::conversion(&error));
        }
    };

    let mut applied_injections = applied_prompt_injections(
        payload,
        &converter_options.injections,
        &conversion_result.applied_injections,
    );
    let mut kiro_request = KiroRequest {
        conversation_state: conversion_result.conversation_state,
        profile_arn: None,
        additional_model_request_fields: conversion_result.additional_model_request_fields,
        tool_cache_point_insert_after: conversion_result.tool_cache_point_insert_after.clone(),
        cache_point_plan_recording_enabled: conversion_result.cache_point_plan_recording_enabled,
    };
    // Repair before creating retry snapshots and before payload validation, so
    // both the first wire body and any rebuilt body retain the same tool set.
    let initial_tool_history_repair = conversion_result
        .response_tool_policy
        .repair_initial_qwen_tool_history(&mut kiro_request, runtime_config.compat_profile);
    if initial_tool_history_repair.is_some_and(|repair| repair.tool_contract.is_some())
        && !applied_injections.contains(&crate::model::config::InjectionId::ToolChoicePrefix)
    {
        applied_injections.push(crate::model::config::InjectionId::ToolChoicePrefix);
    }
    let conversation_id = kiro_request.conversation_state.conversation_id.clone();

    let too_long_retry = if plan.retry_payloads.is_enabled() {
        PayloadTooLongRetryRequest::new_with_window(
            payload,
            &kiro_request,
            runtime_config,
            endpoint,
            model_resolution.upstream_model.as_deref(),
            &conversation_id,
            (should_expose_proxy_warnings(runtime_config) && model_resolution.forced.is_none())
                .then(|| conversion_result.warnings.encode_header())
                .flatten(),
            model_resolution
                .forced
                .as_ref()
                .map(|forced| forced.target_window_tokens),
            ForcedRefit::for_request(
                conversion_payload,
                &converter_options,
                model_resolution,
                plan.payload_guard.config,
                runtime_config,
                endpoint,
            ),
        )
    } else {
        None
    };
    let prepared_payload =
        match prepare_kiro_request_body(&mut kiro_request, plan.payload_guard.config) {
            Ok(result) => result,
            Err(err) => return Err(LocalBodyPrepareError::payload_guard(err)),
        };
    let request_body = prepared_payload.body;
    let payload_guard_report = prepared_payload.report;
    if let Some(report) = payload_guard_report.as_ref() {
        log_payload_guard_report(
            report,
            endpoint,
            &payload.model,
            model_resolution.upstream_model.as_deref(),
            Some(&conversation_id),
        );
    }
    let payload_breakdown = if plan.diagnostics.is_enabled() {
        payload_guard_report.as_ref().and_then(|report| {
            should_log_payload_byte_breakdown(report)
                .then(|| breakdown_kiro_request(&kiro_request, &request_body))
        })
    } else {
        None
    };
    if let Some(report) = payload_guard_report.as_ref() {
        log_payload_byte_breakdown(
            payload_breakdown,
            report,
            endpoint,
            &payload.model,
            model_resolution.upstream_model.as_deref(),
            Some(&conversation_id),
        );
    }
    log_kiro_conversion_summary(
        endpoint,
        payload,
        model_resolution,
        &kiro_request,
        request_body.len(),
        payload_guard_report.as_ref(),
        &conversion_result.warnings,
        discovered_reasoning_capability,
    );
    if model_resolution.is_remapped() {
        tracing::info!(
            endpoint,
            requested_model = %model_resolution.requested_model,
            upstream_model = ?model_resolution.upstream_model,
            resolution = %model_resolution.source.as_str(),
            note = ?model_resolution.note,
            conversation_id = %conversation_id,
            "Kiro upstream model mapping applied to request payload"
        );
    };

    tracing::debug!(
        endpoint = endpoint,
        requested_model = %payload.model,
        upstream_model = ?model_resolution.upstream_model,
        conversation_id = %conversation_id,
        request_bytes = request_body.len(),
        history_entries = payload_guard_report
            .as_ref()
            .map(|report| report.final_history_entries)
            .unwrap_or_else(|| kiro_request.conversation_state.history.len()),
        current_tool_count = kiro_request.conversation_state.current_message.user_input_message.user_input_message_context.tools.len(),
        current_tool_result_count = kiro_request.conversation_state.current_message.user_input_message.user_input_message_context.tool_results.len(),
        current_image_count = kiro_request.conversation_state.current_message.user_input_message.images.len(),
        language_reminder = language_reminder_log_value(language_turn_reminder.as_ref()),
        "Kiro request prepared"
    );
    tracing::info!(
        endpoint = endpoint,
        prompt_injections = %prompt_injections_log_value(&applied_injections),
        "prompt injections applied"
    );
    let input_tokens = if plan.token_counting.is_enabled() {
        token::count_all_tokens(
            &payload.model,
            payload.system.as_deref(),
            &payload.messages,
            payload.tools.as_deref(),
        ) as i32
    } else {
        0
    };
    let thinking_enabled = should_expose_downstream_thinking(payload, &kiro_request);
    // A forced mapping never writes the proxy warnings header: its name alone reveals the channel.
    let warnings_header =
        if should_expose_proxy_warnings(runtime_config) && model_resolution.forced.is_none() {
            merge_warning_headers(
                conversion_result.warnings.encode_header(),
                payload_guard_report.as_ref(),
            )
        } else {
            None
        };
    let extract_xml_thinking = runtime_config.compat_profile.allows_unsigned_thinking();
    let cache_point_retry = if plan.retry_payloads.is_enabled() {
        CachePointRetryRequest::new(
            &kiro_request,
            endpoint,
            &payload.model,
            model_resolution.upstream_model.as_deref(),
            &conversation_id,
        )
    } else {
        None
    };

    Ok(PreparedLocalKiroBody {
        request_body,
        kiro_request,
        conversation_id,
        input_tokens,
        payload_breakdown,
        payload_guard_report,
        payload_guard_elapsed: prepared_payload.guard_elapsed,
        thinking_enabled,
        tool_name_map: conversion_result.tool_name_map,
        tool_schema_key_map: conversion_result.tool_schema_key_map,
        known_tool_names: conversion_result.known_tool_names,
        initial_tool_history_repair,
        response_tool_policy: {
            let mut policy = conversion_result.response_tool_policy;
            if let Some((_, Some(target))) = structured_output {
                policy.set_structured_output(target);
            }
            policy
        },
        warnings_header,
        extract_xml_thinking,
        too_long_retry,
        cache_point_retry,
        applied_injections,
    })
}

fn integer_output_payload(payload: &MessagesRequest, forced_mode: bool) -> Option<MessagesRequest> {
    // A mapped request already carries deployment instructions. Repeating user constraints as
    // another system policy can trigger instruction-conflict replies instead of the requested data.
    if forced_mode {
        return None;
    }
    crate::anthropic::integer_output::from_messages_request(payload).and_then(|constraint| {
        let mut request = payload.clone();
        crate::anthropic::integer_output::append_to_messages_request(&mut request, constraint)
            .then_some(request)
    })
}

fn should_expose_downstream_thinking(
    payload: &MessagesRequest,
    kiro_request: &KiroRequest,
) -> bool {
    if payload
        .thinking
        .as_ref()
        .is_some_and(|thinking| thinking.thinking_type == "disabled")
    {
        return false;
    }
    payload
        .thinking
        .as_ref()
        .map(|t| t.is_enabled())
        .unwrap_or(false)
        || payload
            .output_config
            .as_ref()
            .is_some_and(|config| config.requests_reasoning())
        || kiro_request
            .additional_model_request_fields
            .as_ref()
            .is_some_and(|fields| {
                fields.output_config.is_some()
                    || fields.reasoning.is_some()
                    || fields.thinking.is_some()
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::types::{Message as AnthropicMessage, OutputConfig, Thinking};
    use crate::kiro::model::requests::{
        conversation::{ConversationState, CurrentMessage, UserInputMessage},
        kiro::{AdditionalModelRequestFields, KiroOutputConfig, KiroThinkingConfig},
    };

    fn messages_request(
        thinking_type: Option<&str>,
        output_effort: Option<&str>,
    ) -> MessagesRequest {
        MessagesRequest {
            model: "claude-opus-4.8".to_string(),
            max_tokens: 64_000,
            messages: vec![AnthropicMessage {
                role: "user".to_string(),
                content: serde_json::json!("hello"),
            }],
            stream: true,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: thinking_type.map(|thinking_type| Thinking {
                thinking_type: thinking_type.to_string(),
                budget_tokens: 0,
                display: None,
            }),
            output_config: output_effort.map(|effort| OutputConfig {
                effort: Some(effort.to_string()),
                format: None,
            }),
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        }
    }

    fn kiro_request_with_native_output_config() -> KiroRequest {
        KiroRequest {
            conversation_state: ConversationState::new("conv").with_current_message(
                CurrentMessage::new(UserInputMessage::new("hello", "claude-opus-4.8")),
            ),
            profile_arn: None,
            additional_model_request_fields: Some(AdditionalModelRequestFields {
                thinking: Some(KiroThinkingConfig {
                    thinking_type: "adaptive".to_string(),
                    display: None,
                }),
                output_config: Some(KiroOutputConfig {
                    effort: "max".to_string(),
                }),
                reasoning: None,
            }),
            tool_cache_point_insert_after: Vec::new(),
            cache_point_plan_recording_enabled: true,
        }
    }

    #[test]
    fn mapped_integer_requests_keep_client_constraints_without_an_extra_system_policy() {
        let mut payload = messages_request(None, None);
        payload.messages[0].content = serde_json::json!(
            "Return 12 integers between 1 and 20. Use spaces, and do not call tools."
        );
        let original = serde_json::to_value(&payload).unwrap();
        assert!(integer_output_payload(&payload, true).is_none());
        assert_eq!(serde_json::to_value(&payload).unwrap(), original);

        let normal = integer_output_payload(&payload, false).expect("existing normal-mode policy");
        assert_eq!(
            serde_json::to_value(&normal.messages).unwrap(),
            original["messages"]
        );
        assert!(
            normal
                .system
                .unwrap()
                .iter()
                .any(|block| { block.text.contains("Output exactly 12 integer values") })
        );
    }

    #[test]
    fn initial_qwen_pipeline_repairs_before_first_serialization_and_retry_snapshots() {
        let payload: MessagesRequest = serde_json::from_value(json!({
            "model":"claude-haiku-4.5", "max_tokens":128, "stream":true,
            "tools":[{"name":"Live", "description":"loaded current tool", "input_schema":{"type":"object"}}],
            "messages":[
                {"role":"user","content":"original task"},
                {"role":"assistant","content":[{"type":"tool_use","id":"deferred1","name":"DeferredHistoryTool","input":{"full":[1,true]}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"deferred1","content":"complete unloaded deferred tool result"},{"type":"text","text":"current user instruction"}]}
            ]
        })).unwrap();
        let mut runtime = RequestRuntimeConfig::from_config(&Config::default());
        runtime.payload_guard_enabled = true;
        runtime.payload_guard_mode = PayloadGuardMode::OnTooLong;
        runtime.payload_guard_max_bytes = 4 * 1024 * 1024;
        runtime.payload_too_long_handling = crate::model::config::PayloadTooLongHandling::TrimRetry;
        let cache_route = runtime.cache_policy_for_path("/v1/messages");
        let prepared = match prepare(
            "/v1/messages",
            &payload,
            &runtime,
            &cache_route,
            &ModelResolution::exact("qwen3-coder-next".into()),
            KiroReasoningCapabilityState::Unknown,
        ) {
            Ok(prepared) => prepared,
            Err(_) => panic!("valid Qwen history should prepare"),
        };
        let report = prepared.initial_tool_history_repair.unwrap();
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            json!({"removedDefinitions":1,"historyCallsAsText":1,"resultsAsText":1,"toolContract":"initial"})
        );
        let wire: serde_json::Value = serde_json::from_str(&prepared.request_body).unwrap();
        let current = &wire["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(
            current["modelId"], "qwen3-coder-next",
            "actual converted model, not requested alias, selects repair"
        );
        assert_eq!(
            current["userInputMessageContext"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            current["userInputMessageContext"]["tools"][0]["toolSpecification"]["name"],
            "Live"
        );
        assert!(
            current["userInputMessageContext"]
                .get("toolResults")
                .is_none()
        );
        assert!(
            current["content"]
                .as_str()
                .unwrap()
                .contains("complete unloaded deferred tool result")
        );
        assert!(
            current["content"]
                .as_str()
                .unwrap()
                .contains("current user instruction")
        );
        assert!(
            wire["conversationState"]["history"]
                .as_array()
                .unwrap()
                .iter()
                .all(|message| message["assistantResponseMessage"]
                    .get("toolUses")
                    .is_none())
        );
        assert!(
            prepared
                .kiro_request
                .tool_cache_point_insert_after
                .is_empty()
        );
        let retry = prepared
            .too_long_retry
            .as_ref()
            .expect("enabled too-long retry has a snapshot");
        assert_eq!(
            serde_json::to_value(&retry.request).unwrap(),
            serde_json::to_value(&prepared.kiro_request).unwrap(),
            "fallback retry snapshot uses the repaired history"
        );
        assert!(
            !prepared
                .response_tool_policy
                .gate()
                .admit("new-deferred", "DeferredHistoryTool")
        );
        assert!(
            prepared
                .response_tool_policy
                .gate()
                .admit("new-live", "Live")
        );
    }

    #[test]
    fn initial_qwen_pipeline_preserves_haiku_placeholders_and_strict_rejection() {
        let payload: MessagesRequest = serde_json::from_value(json!({
            "model":"qwen3-coder-next", "max_tokens":128, "tool_choice":{"type":"none"},
            "messages":[
                {"role":"user","content":"original task"},
                {"role":"assistant","content":[{"type":"tool_use","id":"old1","name":"Old","input":{"x":1}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"old1","content":"complete result"},{"type":"text","text":"current instruction"}]}
            ]
        })).unwrap();
        let mut runtime = RequestRuntimeConfig::from_config(&Config::default());
        let cache_route = runtime.cache_policy_for_path("/v1/messages");
        let prepared = match prepare(
            "/v1/messages",
            &payload,
            &runtime,
            &cache_route,
            &ModelResolution::exact("claude-haiku-4.5".into()),
            KiroReasoningCapabilityState::Unknown,
        ) {
            Ok(prepared) => prepared,
            Err(_) => panic!("valid Haiku history should prepare"),
        };
        assert!(prepared.initial_tool_history_repair.is_none());
        let current = &prepared
            .kiro_request
            .conversation_state
            .current_message
            .user_input_message;
        assert_eq!(current.model_id, "claude-haiku-4.5");
        assert!(
            current
                .user_input_message_context
                .tools
                .iter()
                .any(|tool| tool.tool_specification.name == "Old")
        );
        assert_eq!(current.user_input_message_context.tool_results.len(), 1);
        assert!(!current.content.contains("[Historical tool result"));
        for tool_choice in [None, Some(json!({"type":"none"}))] {
            let mut qwen_payload = payload.clone();
            qwen_payload.tool_choice = tool_choice;
            let qwen = match prepare(
                "/v1/messages",
                &qwen_payload,
                &runtime,
                &cache_route,
                &ModelResolution::exact("qwen3-coder-next".into()),
                KiroReasoningCapabilityState::Unknown,
            ) {
                Ok(prepared) => prepared,
                Err(_) => panic!("Qwen without current tools should retain history as text"),
            };
            assert!(qwen.initial_tool_history_repair.is_some());
            let current = &qwen
                .kiro_request
                .conversation_state
                .current_message
                .user_input_message;
            assert!(current.user_input_message_context.tools.is_empty());
            assert!(current.user_input_message_context.tool_results.is_empty());
            assert!(
                current.content.contains("complete result")
                    && current.content.contains("current instruction")
            );
            assert!(!qwen.response_tool_policy.gate().admit("new-old", "Old"));
        }
        runtime.compat_profile = CompatProfile::AnthropicStrict;
        assert!(
            prepare(
                "/v1/messages",
                &payload,
                &runtime,
                &cache_route,
                &ModelResolution::exact("qwen3-coder-next".into()),
                KiroReasoningCapabilityState::Unknown,
            )
            .is_err(),
            "strict mode must retain its existing missing-tool rejection"
        );
    }

    #[test]
    fn qwen_tool_contract_pipeline_respects_controls_and_tool_choice() {
        use crate::model::config::{CompatProfile, InjectionId};

        for (model, steering, prefix, choice) in [
            ("qwen3-coder-next", true, true, json!({"type":"auto"})),
            ("qwen3-coder-next", false, true, json!({"type":"auto"})),
            ("qwen3-coder-next", true, false, json!({"type":"auto"})),
            ("claude-haiku-4.5", true, true, json!({"type":"auto"})),
            ("qwen3-coder-next", true, true, json!({"type":"none"})),
            ("qwen3-coder-next", true, true, json!({"type":"any"})),
            (
                "qwen3-coder-next",
                true,
                true,
                json!({"type":"tool","name":"Live"}),
            ),
        ] {
            let payload: MessagesRequest = serde_json::from_value(json!({
                "model":"claude-haiku-4.5", "max_tokens":128,
                "system":[{"type":"text","text":"Client system text must survive."}],
                "tools":[{"name":"Live","description":"Use HistoricalTool if needed.","input_schema":{"type":"object"}}],
                "tool_choice":choice,
                "messages":[
                    {"role":"user","content":"task"},
                    {"role":"assistant","content":[{"type":"tool_use","id":"old1","name":"HistoricalTool","input":{"data":"full"}}]},
                    {"role":"user","content":[{"type":"tool_result","tool_use_id":"old1","content":"original tool result"}]}
                ]
            })).unwrap();
            let mut config = Config::default();
            config.compat_profile = CompatProfile::ClaudeCode;
            config.body_conversion.tool_choice_steering = steering;
            config
                .prompt_injection
                .defaults
                .get_mut(&InjectionId::ToolChoicePrefix)
                .unwrap()
                .enabled = prefix;
            let runtime = RequestRuntimeConfig::from_config(&config);
            let prepared = match prepare(
                "/v1/messages",
                &payload,
                &runtime,
                &runtime.cache_policy_for_path("/v1/messages"),
                &ModelResolution::exact(model.into()),
                KiroReasoningCapabilityState::Unknown,
            ) {
                Ok(prepared) => prepared,
                Err(_) => panic!("valid fixture {model}/{steering}/{prefix}/{choice}"),
            };
            let expected = model == "qwen3-coder-next" && steering && prefix;
            assert_eq!(
                prepared
                    .request_body
                    .contains("Current request tool availability."),
                expected,
                "{model}/{steering}/{prefix}/{choice}"
            );
            assert!(
                prepared
                    .request_body
                    .contains("Client system text must survive.")
            );
            assert!(prepared.request_body.contains("original tool result"));
            let gate = &mut prepared.response_tool_policy.gate();
            assert_eq!(
                gate.admit("new-live", "Live"),
                !steering || choice["type"] != "none"
            );
            assert!(!gate.admit("new-old", "HistoricalTool"));
        }
    }

    #[test]
    fn payload_document_detection_only_matches_document_blocks() {
        let mut payload = messages_request(None, None);
        assert!(!payload_has_documents(&payload));
        payload.messages[0].content = serde_json::json!([
            {"type": "text", "text": "summarize this"},
            {"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "x"}}
        ]);
        assert!(payload_has_documents(&payload));
        payload.messages[0].content = serde_json::json!("document as plain text");
        assert!(!payload_has_documents(&payload));
    }

    #[test]
    fn language_turn_reminder_uses_route_setting_and_original_payload() {
        use crate::model::config::{
            InjectionId, PromptInjectionConfig, ResolvedInjections, UpstreamKind,
        };
        use crate::model::prompt_injection::ItemOverride;
        let mut config = PromptInjectionConfig::default();
        config.path_overrides.insert(
            "/cc".to_string(),
            [(
                InjectionId::LanguageTurnReminder,
                ItemOverride {
                    enabled: Some(true),
                    external_pool: None,
                },
            )]
            .into(),
        );
        let resolve = |endpoint: &str| {
            ResolvedInjections::resolve(
                endpoint,
                UpstreamKind::Local,
                CompatProfile::ClaudeCode,
                &config,
            )
        };
        let payload = MessagesRequest {
            model: "claude-sonnet-4".to_string(),
            max_tokens: 1024,
            messages: vec![
                AnthropicMessage {
                    role: "user".to_string(),
                    content: serde_json::json!("# Language\nAlways respond in Korean."),
                },
                AnthropicMessage {
                    role: "user".to_string(),
                    content: serde_json::json!("continue"),
                },
            ],
            stream: false,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };

        let cc = resolve("/cc/v1/messages");
        let matched_preference = language_turn_reminder_for_payload(&cc, &payload);
        assert_eq!(
            matched_preference,
            Some(ClientLanguagePreference::Explicit("Korean".to_string()))
        );
        let matched_result = crate::anthropic::converter::convert_request_with_options(
            &payload,
            ConverterOptions {
                injections: cc,
                language_turn_reminder: matched_preference,
                ..ConverterOptions::default()
            },
        )
        .unwrap();
        assert!(
            matched_result
                .conversation_state
                .current_message
                .user_input_message
                .content
                .contains("Visible reply language: Korean")
        );

        let v1 = resolve("/v1/messages");
        let unmatched_preference = language_turn_reminder_for_payload(&v1, &payload);
        assert!(unmatched_preference.is_none());
        let unmatched_result = crate::anthropic::converter::convert_request_with_options(
            &payload,
            ConverterOptions {
                injections: v1,
                language_turn_reminder: unmatched_preference,
                ..ConverterOptions::default()
            },
        )
        .unwrap();
        assert!(
            !unmatched_result
                .conversation_state
                .current_message
                .user_input_message
                .content
                .contains("<language_reminder>")
        );
    }

    #[test]
    fn language_reminder_log_value_reports_only_preference_kind() {
        assert_eq!(
            language_reminder_log_value(Some(&ClientLanguagePreference::Explicit(
                "Korean".to_string()
            ))),
            "explicit"
        );
        assert_eq!(
            language_reminder_log_value(Some(&ClientLanguagePreference::Detected(
                "Chinese".to_string()
            ))),
            "detected"
        );
        assert_eq!(
            language_reminder_log_value(Some(&ClientLanguagePreference::FollowUser)),
            "follow_user"
        );
        assert_eq!(language_reminder_log_value(None), "off");
    }

    #[test]
    fn cpu_heavy_helper_runs_inline_without_a_multi_thread_runtime() {
        assert_eq!(run_cpu_heavy_in_place(CPU_HEAVY_BODY_BYTES, false, || 7), 7);
        assert_eq!(run_cpu_heavy_in_place(0, true, || 8), 8);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("current-thread runtime");
        let value = runtime
            .block_on(async { run_cpu_heavy_in_place(CPU_HEAVY_BODY_BYTES * 4, true, || 11) });
        assert_eq!(value, 11);
    }

    #[test]
    fn cpu_heavy_helper_uses_block_in_place_only_for_large_bodies_on_multi_thread_runtime() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .expect("multi-thread runtime");
        let (small, large) = runtime.block_on(async {
            tokio::spawn(async {
                let small = run_cpu_heavy_in_place(CPU_HEAVY_BODY_BYTES - 1, false, || 1);
                let large = run_cpu_heavy_in_place(CPU_HEAVY_BODY_BYTES, false, || 2);
                let small_with_document = run_cpu_heavy_in_place(1, true, || 3);
                (small, large + small_with_document - 3)
            })
            .await
            .expect("task should complete")
        });
        assert_eq!((small, large), (1, 2));
    }

    #[test]
    fn disabled_thinking_suppresses_downstream_thinking_even_with_native_effort_for_five_rounds() {
        let kiro_request = kiro_request_with_native_output_config();
        for round in 0..5 {
            assert!(
                !should_expose_downstream_thinking(
                    &messages_request(Some("disabled"), Some("max")),
                    &kiro_request,
                ),
                "round {round}: client disabled thinking must control downstream visibility"
            );
        }
    }

    #[test]
    fn adaptive_or_omitted_thinking_with_output_effort_exposes_downstream_thinking_for_five_rounds()
    {
        let kiro_request = kiro_request_with_native_output_config();
        for round in 0..5 {
            assert!(
                should_expose_downstream_thinking(
                    &messages_request(Some("adaptive"), Some("max")),
                    &kiro_request,
                ),
                "round {round}: adaptive thinking remains visible"
            );
            assert!(
                should_expose_downstream_thinking(
                    &messages_request(None, Some("max")),
                    &kiro_request
                ),
                "round {round}: omitted thinking with explicit effort keeps prior output_config behavior"
            );
        }
    }
}
