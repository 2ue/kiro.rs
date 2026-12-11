use super::*;

pub(super) use crate::common::contracts::ingress::IngressError as EntryRequestError;
#[cfg(test)]
use crate::platform::claude::features::apply::entry_error_from_multimodal_preprocessing;
pub(super) fn route_guard_config(
    config: crate::config::prompt_injection::RoutePayloadGuardConfig,
    shaping: Option<PayloadShapingConfig>,
) -> crate::config::PayloadGuardConfig {
    let mut shaping_config = shaping.unwrap_or_default();
    shaping_config.enabled = shaping.is_some() && shaping_config.enabled;
    crate::config::PayloadGuardConfig {
        enabled: config.enabled,
        max_bytes: config.max_bytes.saturating_sub(config.safety_margin_bytes),
        trim_history: config.trim_history,
        shaping: shaping_config,
    }
}

const MAX_ENTRY_ERROR_MESSAGE_CHARS: usize = 512;

pub(super) async fn handle_messages_endpoint(
    state: AppState,
    headers: HeaderMap,
    raw_body: Bytes,
    endpoint: String,
    request_api_key_id: Option<String>,
    ingress_id: Option<String>,
    attribution: Option<RequestRejectionAttribution>,
) -> Response {
    let runtime_config = request_runtime_config(&state);
    let inference_attempt_budget = Arc::new(InferenceAttemptBudget::new(
        runtime_config.inference_upstream_max_attempts,
    ));
    inference_attempt_budget.set_dispatch_route(&endpoint);
    inference_attempt_budget.set_dispatch_deadline_after(Duration::from_secs(
        runtime_config
            .accounts
            .effective_dispatch_max_wait_secs()
            .max(1),
    ));
    let adapter = state.adapter;
    if state.request_context.is_some()
        && headers.get(header::CONTENT_TYPE).is_some_and(|value| {
            value.to_str().ok().is_none_or(|value| {
                let mime = value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                mime != "application/json"
                    && !(mime.starts_with("application/") && mime.ends_with("+json"))
            })
        })
    {
        let error = EntryRequestError {
            status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
            error_type: "invalid_request_error",
            message: crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE.into(),
            reason: "unsupported_content_type",
            original_effort: None,
        };
        let request_id = envelope::request_id();
        record_entry_request_error_facts(
            adapter,
            attribution.as_ref(),
            &endpoint,
            &request_id,
            &error,
            None,
        );
        return error.to_response_with_adapter(&request_id, adapter);
    }
    let raw_probe = adapter.ingress().probe_with_context(
        &raw_body,
        &endpoint,
        state.request_context.as_deref(),
    );
    if let Some(error) = raw_probe.rejection.as_ref() {
        let request_id = envelope::request_id();
        record_entry_request_error_facts(
            adapter,
            attribution.as_ref(),
            &endpoint,
            &request_id,
            error,
            Some(&raw_probe.facts),
        );
        return error.to_response_with_adapter(&request_id, adapter);
    }
    let effective = match route_feature_body(
        &state,
        &headers,
        &endpoint,
        &raw_body,
        &runtime_config,
        &raw_probe,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            let request_id = envelope::request_id();
            record_entry_request_error_facts(
                adapter,
                attribution.as_ref(),
                &endpoint,
                &request_id,
                &error,
                Some(&raw_probe.facts),
            );
            return error.to_response_with_adapter(&request_id, adapter);
        }
    };
    let crate::platform::features::FeatureOutcome {
        body: effective_raw_body,
        facts: effective_facts,
    } = effective;
    let endpoint = effective_facts.endpoint_label.clone();
    post_messages_inner(
        state,
        headers,
        effective_raw_body,
        effective_facts,
        raw_body,
        endpoint,
        inference_attempt_budget,
        request_api_key_id,
        ingress_id,
        attribution,
    )
    .await
}

async fn route_feature_body(
    state: &AppState,
    headers: &HeaderMap,
    endpoint: &str,
    raw: &Bytes,
    runtime: &RequestRuntimeConfig,
    probe: &crate::platform::ingress::IngressProbe,
) -> Result<crate::platform::features::FeatureOutcome, EntryRequestError> {
    let features = runtime.route_features_for(endpoint);
    let injections = runtime.injections_for(endpoint);
    let missing_max_tokens_rejected = features
        .missing_max_tokens
        .is_some_and(|config| config.policy == MissingMaxTokensPolicy::Reject)
        && !probe.max_tokens_present;
    let resolved_max_output_tokens = if features.reasoning_compat.is_some()
        && probe.rejection.is_none()
        && probe.complete_top_level_object
        && !missing_max_tokens_rejected
    {
        value_model_limit(state, runtime, &probe.facts)
    } else {
        None
    };
    let mut context = crate::platform::features::RouteFeatureContext {
        headers,
        features,
        injections: &injections,
        compat_profile: runtime.compat_profile,
        resolved_max_output_tokens,
    };
    context.retain_supported(state.adapter.route_features().supported());
    state
        .adapter
        .route_features()
        .apply(context, raw, &probe.facts)
        .await
}

#[cfg(test)]
pub(super) struct EffectiveBody(Bytes);

#[cfg(test)]
impl EffectiveBody {
    pub(super) fn apply(&self, _raw: &Bytes) -> Bytes {
        self.0.clone()
    }
}

#[cfg(test)]
pub(super) async fn route_body_patches(
    state: &AppState,
    headers: &HeaderMap,
    endpoint: &str,
    raw: &Bytes,
    runtime: &RequestRuntimeConfig,
) -> Result<EffectiveBody, EntryRequestError> {
    let probe = state.adapter.ingress().probe(raw, endpoint);
    let outcome = route_feature_body(state, headers, endpoint, raw, runtime, &probe).await?;
    let model = probe
        .facts
        .requested_model
        .clone()
        .unwrap_or_else(|| "claude-opus-5-5".to_string());
    let shaped = crate::platform::claude::request_shape::apply(outcome.body, &model, &model);
    Ok(EffectiveBody(shaped))
}

fn value_model_limit(
    state: &AppState,
    runtime: &RequestRuntimeConfig,
    facts: &crate::common::contracts::facts::RequestFacts,
) -> Option<i32> {
    let model = facts.requested_model.as_deref()?;
    let platform = state.adapter.platform();
    let catalog = &state.model_capabilities;
    // 命中全局映射时按映射目标查上限，查不到再按请求原名查；都是精确名字。
    catalog
        .resolve_model_for_platform(platform, model, &runtime.model_mapping)
        .upstream_model
        .as_deref()
        .and_then(|model| catalog.max_output_tokens_for_platform(platform, model))
        .or_else(|| catalog.max_output_tokens_for_platform(platform, model))
}

impl EntryRequestError {
    pub(super) fn to_response(&self, request_id: &str) -> Response {
        let mut response = envelope::error_response_with_id_and_headers(
            self.status,
            self.error_type,
            envelope::public_message_with_error_id(&self.message, request_id),
            request_id,
            [("x-error-id", request_id.to_string())],
        );
        if self.status.as_u16() == 529 {
            response.headers_mut().insert(
                header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
        }
        response
    }

    pub(super) fn to_response_with_adapter(
        &self,
        request_id: &str,
        adapter: &'static dyn crate::platform::PlatformAdapter,
    ) -> Response {
        if adapter.platform() == crate::common::contracts::platform::Platform::Claude {
            return self.to_response(request_id);
        }
        self.to_response_with_renderer(request_id, adapter.error_renderer())
    }

    fn to_response_with_renderer(
        &self,
        request_id: &str,
        renderer: &dyn crate::platform::errors::DownstreamErrorRenderer,
    ) -> Response {
        let status = renderer.public_status(self.status, self.error_type);
        let message = if status == StatusCode::TOO_MANY_REQUESTS {
            crate::common::public_error::PUBLIC_RATE_LIMIT_MESSAGE
        } else if status.is_server_error() {
            crate::common::public_error::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE
        } else {
            crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE
        };
        let error = renderer.prepare_public_error(
            crate::common::contracts::errors::PublicError {
                status: self.status,
                error_type: self.error_type.to_string(),
                message: message.to_string(),
                headers: (self.status.as_u16() == 529)
                    .then(|| ("retry-after", "1".to_string()))
                    .into_iter()
                    .collect(),
            },
            request_id,
            request_id,
        );
        renderer.render(&error, request_id)
    }

    fn rejection_reason(&self) -> RequestRejectionReason {
        match self.reason {
            "strict_request_protocol_contamination" => {
                RequestRejectionReason::StrictRequestProtocolContamination
            }
            "image_processing_capacity" => RequestRejectionReason::MultimodalCapacity,
            _ => RequestRejectionReason::RequestEntryInvalid,
        }
    }
}

#[cfg(test)]
use crate::platform::claude::ingress::apply_missing_max_tokens_policy;
#[cfg(test)]
pub(super) use crate::platform::claude::ingress::{
    parse_messages_payload, parse_messages_payload_with_probe,
};

#[cfg(test)]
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
                    "entryMessage": bounded_entry_error_message(&error.message),
                    "originalEffort": original_effort,
                }),
                None => serde_json::json!({
                    "entryReason": error.reason,
                    "entryMessage": bounded_entry_error_message(&error.message),
                }),
            }),
            raw_probe.and_then(request_rejection_usage_context_from_probe),
        );
    }
}

fn record_entry_request_error_facts(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    attribution: Option<&RequestRejectionAttribution>,
    endpoint: &str,
    request_id: &str,
    error: &EntryRequestError,
    facts: Option<&crate::common::contracts::facts::RequestFacts>,
) {
    if let Some(attribution) = attribution {
        attribution.record_with_metadata_and_context(
            error.rejection_reason(), "request_entry", adapter.error_renderer().public_status(error.status, error.error_type), request_id, endpoint,
            Some(match error.original_effort.as_deref() {
                Some(original_effort) => serde_json::json!({
                    "entryReason": error.reason, "entryMessage": bounded_entry_error_message(&error.message), "originalEffort": original_effort,
                }),
                None => serde_json::json!({ "entryReason": error.reason, "entryMessage": bounded_entry_error_message(&error.message) }),
            }),
            facts.and_then(|facts| {
                let codec = adapter.request_cache();
                let routing = codec.routing(facts);
                let context = crate::usage::RequestRejectionUsageContext {
                    model: routing.model_hint.map(str::trim).filter(|model| !model.is_empty()).map(str::to_string),
                    stream: routing.stream_hint,
                    requested_max_tokens: facts.max_output_tokens.filter(|value| *value > 0),
                    ..Default::default()
                };
                (!context.is_empty()).then_some(context)
            }),
        );
    }
}

#[cfg(test)]
fn request_rejection_usage_context_from_probe(
    probe: &RawMessagesBodyProbe,
) -> Option<crate::usage::RequestRejectionUsageContext> {
    let context = crate::usage::RequestRejectionUsageContext {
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
    use crate::common::auth::RequestApiKeyStore;
    use crate::config::{DEFAULT_MISSING_MAX_TOKENS_VALUE, RequestAdmissionConfig};
    use crate::gateway::admission::RequestAdmissionController;
    use crate::shaping::creation_control::PromptCacheCreationController;
    use crate::shaping::tracker::PromptCacheTracker;
    use crate::usage::{UsageRecordQuery, UsageRecordStatus, UsageRecorder, UsageSource};

    /// messages 入口遇到远程多模态下载并发已满时按 529 overloaded_error 返回并带 retry-after，
    /// 客户端会重试；其它预处理失败仍是 400 请求错误。
    #[test]
    fn multimodal_capacity_maps_to_retryable_overload() {
        let capacity = entry_error_from_multimodal_preprocessing(
            body_processing::REMOTE_MULTIMODAL_CAPACITY_ERROR.to_string(),
        );
        assert_eq!(capacity.status.as_u16(), 529);
        assert_eq!(capacity.error_type, "overloaded_error");
        assert_eq!(
            capacity.rejection_reason(),
            RequestRejectionReason::MultimodalCapacity
        );
        let response = capacity.to_response("req_capacity");
        assert_eq!(response.status().as_u16(), 529);
        assert_eq!(
            response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("1")
        );

        let invalid =
            entry_error_from_multimodal_preprocessing("unsupported image URL media type".into());
        assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid.error_type, "invalid_request_error");
        let response = invalid.to_response("req_invalid");
        assert!(response.headers().get(header::RETRY_AFTER).is_none());
    }

    fn test_state(recorder: Arc<UsageRecorder>) -> AppState {
        AppState::new(
            Arc::new(RequestApiKeyStore::new(["test-key"])),
            recorder,
            Arc::new(PromptCacheTracker::default()),
            Arc::new(PromptCacheCreationController::default()),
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

            let route = external_route_request_raw(
                &state,
                &runtime_config,
                HeaderMap::new(),
                effective.clone(),
                "/claude/cc/v1/messages",
                "req_missing_max_raw_route".to_string(),
                Arc::new(InferenceAttemptBudget::new(4)),
                None,
                None,
                Arc::new(probe_raw_messages_body(&effective)),
            );
            assert_eq!(route.effective_raw_body, expected);
            assert_eq!(route.raw_body, expected);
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
                "/claude/cc/v1/messages",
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
            crate::platform::claude::features::reasoning_compat::raw_output_effort_for_record(
                &raw, &raw_probe,
            );
        assert_eq!(original.as_deref(), Some("Turbo"));
        let error = EntryRequestError::invalid(message, "invalid_reasoning_protocol")
            .with_original_effort(original);
        record_entry_request_error(
            Some(&attribution),
            "/claude/minea/v1/messages",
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
            "/claude/minea/v1/messages",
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
        let defaults = crate::config::LocalRequestCompatConfig::default();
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

        let off = crate::config::LocalRequestCompatConfig {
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
    fn malformed_json_parse_error_can_be_recorded_at_entry() {
        let recorder = Arc::new(UsageRecorder::new(10));
        let attribution = test_attribution(recorder.clone());
        let raw = Bytes::from_static(br#"{"model":"claude-sonnet-4-5","max_tokens":16"#);
        let error = parse_messages_payload(&raw, "req_entry_bad_json").expect_err("malformed json");

        for count in 1..=5 {
            record_entry_request_error(
                Some(&attribution),
                "/claude/v1/messages",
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

    #[tokio::test]
    async fn messages_entry_normalizes_omitted_or_conflicting_thinking_controls_before_dispatch() {
        let state = test_state(Arc::new(UsageRecorder::new(10)));
        state.runtime.install_local(|config| {
            config.route_features.defaults.missing_max_tokens =
                Some(MissingMaxTokensConfig::default());
            config.route_features.defaults.reasoning_compat =
                Some(LocalRequestCompatConfig::default());
        });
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
            "/claude/v1/messages",
            "/claude/cc/v1/messages",
            "/claude/na/v1/messages",
            "/claude/ha/v1/messages",
            "/claude/demo/v1/messages",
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
                    )
                    .await;
                    assert_eq!(
                        response.status(),
                        StatusCode::from_u16(529).unwrap(),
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
}

#[cfg(test)]
mod g4_platform_error_tests {
    use super::*;

    #[tokio::test]
    async fn gemini_entry_error_uses_fixed_message_once_and_original529_retry_hint() {
        let renderer = crate::platform::gemini::errors::GeminiDownstreamErrorRenderer;
        for (status, expected, error_type) in [
            (StatusCode::BAD_REQUEST, 400, "invalid_request_error"),
            (StatusCode::from_u16(529).unwrap(), 503, "overloaded_error"),
        ] {
            let error = EntryRequestError {
                status,
                error_type,
                message: "private input (request-id: old-id)".to_string(),
                reason: "request_invalid",
                original_effort: None,
            };
            let response = error.to_response_with_renderer("req-entry", &renderer);
            assert_eq!(response.status().as_u16(), expected);
            assert_eq!(response.headers()["x-error-id"], "req-entry");
            assert_eq!(
                response.headers().contains_key("retry-after"),
                expected == 503
            );
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let message = value["error"]["message"].as_str().unwrap();
            assert_eq!(message.matches("error id:").count(), 1);
            assert!(!message.contains("private input"));
            assert!(!message.contains("old-id"));
        }
    }

    #[tokio::test]
    async fn claude_entry_error_adapter_wrapper_preserves_legacy_response_bytes() {
        let error = EntryRequestError {
            status: StatusCode::BAD_REQUEST,
            error_type: "invalid_request_error",
            message: "detailed legacy message".into(),
            reason: "request_invalid",
            original_effort: None,
        };
        let legacy = error.to_response("req-claude");
        let wrapped = error.to_response_with_adapter(
            "req-claude",
            crate::platform::adapter(crate::platform::Platform::Claude),
        );
        assert_eq!(legacy.status(), wrapped.status());
        assert_eq!(legacy.headers(), wrapped.headers());
        assert_eq!(
            axum::body::to_bytes(legacy.into_body(), 4096)
                .await
                .unwrap(),
            axum::body::to_bytes(wrapped.into_body(), 4096)
                .await
                .unwrap()
        );
    }
}
