//! 调度职责：forward。

use super::*;

#[cfg(test)]
pub(super) fn cache_usage_from_any_value(value: &serde_json::Value) -> Option<CacheUsage> {
    usage_codec().read_usage_value(value)
}

pub(super) struct ProjectedNonStreamBody {
    pub(super) body: Bytes,
    pub(super) usage_capture: ExternalUsageCapture,
    pub(super) protocol_contamination: bool,
}

impl ProjectedNonStreamBody {
    fn without_protocol_contamination(body: Bytes, usage_capture: ExternalUsageCapture) -> Self {
        Self {
            body,
            usage_capture,
            protocol_contamination: false,
        }
    }
}

#[cfg(test)]
pub(super) fn maybe_project_non_stream_usage(
    bytes: Bytes,
    projection: Option<&ExternalUsageProjectionContext>,
) -> ProjectedNonStreamBody {
    maybe_project_non_stream_usage_with_tools(bytes, projection, std::iter::empty())
}

#[cfg(test)]
pub(super) fn maybe_project_non_stream_usage_with_tools(
    bytes: Bytes,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
) -> ProjectedNonStreamBody {
    process_non_stream_response_usage(bytes, None, projection, known_tool_names)
}

#[cfg(test)]
pub(super) fn process_non_stream_response_usage(
    bytes: Bytes,
    route: Option<&DispatchRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
) -> ProjectedNonStreamBody {
    process_non_stream_response_usage_with_repair(bytes, route, projection, known_tool_names, None)
}

#[cfg(test)]
pub(super) fn process_non_stream_response_usage_with_repair(
    bytes: Bytes,
    route: Option<&DispatchRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
    zero_repair: Option<zero_usage_repair::ZeroUsageRepairContext>,
) -> ProjectedNonStreamBody {
    let adapter = route
        .map(|route| route.ctx.adapter)
        .unwrap_or_else(|| crate::platform::adapter(crate::platform::Platform::Claude));
    process_non_stream_response_usage_with_adapter(
        adapter,
        bytes,
        route,
        projection,
        known_tool_names,
        zero_repair,
    )
}

pub(super) fn process_non_stream_response_usage_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    bytes: Bytes,
    route: Option<&DispatchRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    known_tool_names: impl IntoIterator<Item = String>,
    zero_repair: Option<zero_usage_repair::ZeroUsageRepairContext>,
) -> ProjectedNonStreamBody {
    let mut usage_capture = ExternalUsageCapture {
        platform: adapter.platform(),
        request_input_tokens: route
            .map(|route| estimated_external_request_input_tokens(route, projection)),
        ..Default::default()
    };
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        if let Some(estimated) =
            estimate_unrecognized_non_stream_response_usage(route, projection, None)
        {
            apply_estimated_usage_capture(
                &mut usage_capture,
                estimated,
                "unrecognized_success_body",
            );
        }
        return ProjectedNonStreamBody::without_protocol_contamination(bytes, usage_capture);
    };
    usage_capture.observe_raw_upstream_usage(adapter.usage_codec(), &value);
    let raw_patch = adapter.usage_codec().read_raw_response_patch(&value);
    usage_capture.upstream_usage.apply_patch(raw_patch);
    usage_capture.downstream_stop_reason = adapter.stream_semantics().stop_reason(&value);
    usage_capture.upstream_response_model =
        adapter.response_model_rewriter().declared_model(&value);
    let sanitized = route.is_none_or(|route| route.features.history_sanitize_enabled)
        && adapter
            .body_features()
            .sanitize_response_content(&mut value, known_tool_names.into_iter().collect());

    if let Some((candidate_path, pointer)) =
        adapter.usage_codec().select_non_stream_candidate(&value)
    {
        usage_capture.usage_candidate_path = Some(candidate_path.to_string());
        let response_output_estimate = adapter.usage_codec().estimate_non_stream_output(&value);
        usage_capture.estimated_output_tokens = response_output_estimate.unwrap_or(0).max(0);
        let mut changed = false;
        {
            let Some(usage) = value.pointer_mut(pointer) else {
                return ProjectedNonStreamBody {
                    body: bytes,
                    usage_capture,
                    protocol_contamination: sanitized,
                };
            };
            let normalized = adapter.usage_codec().normalize(usage);
            let repaired = zero_repair
                .map(|ctx| {
                    zero_usage_repair::repair_usage_value(
                        usage,
                        None,
                        response_output_estimate.unwrap_or(0),
                        &ctx.with_known_request_input_tokens(usage_capture.request_input_tokens),
                    )
                })
                .unwrap_or_default();
            let raw_usage = if repaired.any() {
                zero_usage_repair::mark_estimated(&mut usage_capture, repaired);
                adapter.usage_codec().read_usage_value(usage)
            } else {
                normalized.usage
            };
            usage_capture.raw = raw_usage;
            usage_capture.reported = raw_usage;
            changed |= normalized.changed || repaired.any();

            if let Some(projected) = project_usage_value_with_adapter(
                adapter,
                usage,
                projection,
                true,
                response_output_estimate,
            ) {
                usage_capture.request_input_tokens = Some(projected.request_input_tokens);
                usage_capture.shaped = Some(projected.shaped);
                usage_capture.reported = adapter
                    .usage_codec()
                    .read_reported_usage(usage)
                    .or(Some(projected.reported))
                    .or(normalized.usage);
                usage_capture.projected = true;
                changed = true;
            }
        }

        if let Some(reported) = usage_capture.reported.or(usage_capture.raw) {
            changed |= adapter.usage_codec().write_candidate_body_usage(
                &mut value,
                pointer,
                reported,
                usage_capture.projected,
            );
        }

        let body = if sanitized || changed {
            serde_json::to_vec(&value)
                .map(Bytes::from)
                .unwrap_or_else(|_| bytes.clone())
        } else {
            bytes
        };
        return ProjectedNonStreamBody {
            body,
            usage_capture,
            protocol_contamination: sanitized,
        };
    }

    if let Some(estimated) = adapter
        .usage_codec()
        .is_non_stream_response(&value)
        .then(|| estimate_non_stream_response_usage(route, projection, &value))
        .flatten()
    {
        apply_estimated_usage_capture(&mut usage_capture, estimated, "missing_upstream_usage");
        adapter
            .usage_codec()
            .write_body_usage(&mut value, estimated.reported, estimated.projected);
        if let Some(ctx) = zero_repair.as_ref() {
            zero_usage_repair::apply_fallback_to_estimated_body(
                &mut value,
                &mut usage_capture,
                ctx,
            );
        }
        let body = serde_json::to_vec(&value)
            .map(Bytes::from)
            .unwrap_or_else(|_| bytes.clone());
        return ProjectedNonStreamBody {
            body,
            usage_capture,
            protocol_contamination: sanitized,
        };
    }

    if let Some(estimated) =
        estimate_unrecognized_non_stream_response_usage(route, projection, Some(&value))
    {
        apply_estimated_usage_capture(&mut usage_capture, estimated, "unrecognized_success_body");
        if value.is_object() {
            adapter.usage_codec().write_body_usage(
                &mut value,
                estimated.reported,
                estimated.projected,
            );
            let body = serde_json::to_vec(&value)
                .map(Bytes::from)
                .unwrap_or_else(|_| bytes.clone());
            return ProjectedNonStreamBody {
                body,
                usage_capture,
                protocol_contamination: sanitized,
            };
        }
    }

    ProjectedNonStreamBody {
        body: if sanitized {
            serde_json::to_vec(&value).map(Bytes::from).unwrap_or(bytes)
        } else {
            bytes
        },
        usage_capture,
        protocol_contamination: sanitized,
    }
}

/// Rebuild the parsed events after the bytes were rewritten.
///
/// The chunk facts are derived from the parsed events, and they are checked
/// against the bytes actually forwarded, so both sides have to describe the
/// same payload.
fn reparse_stream_batch(bytes: &[u8]) -> Vec<crate::common::contracts::sse::ParsedSseEvent> {
    let mut events = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let end = crate::dispatch::sse::find_sse_event_delimiter(rest)
            .map(|(index, length)| index + length)
            .unwrap_or(rest.len());
        let (piece, tail) = rest.split_at(end);
        events.push(crate::dispatch::sse::parse(bytes::Bytes::copy_from_slice(
            piece,
        )));
        rest = tail;
    }
    events
}

fn estimate_non_stream_response_usage(
    route: Option<&DispatchRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    value: &serde_json::Value,
) -> Option<EstimatedExternalUsage> {
    let route = route?;
    let request_input_tokens = estimated_external_request_input_tokens(route, projection);
    let output_tokens = route
        .ctx
        .adapter
        .usage_codec()
        .estimate_non_stream_output(value)
        .unwrap_or(0);
    Some(estimated_external_usage_from_parts_with_adapter(
        route.ctx.adapter,
        request_input_tokens,
        output_tokens,
        projection,
        true,
    ))
}

fn estimate_unrecognized_non_stream_response_usage(
    route: Option<&DispatchRequest>,
    projection: Option<&ExternalUsageProjectionContext>,
    value: Option<&serde_json::Value>,
) -> Option<EstimatedExternalUsage> {
    let route = route?;
    let request_input_tokens = estimated_external_request_input_tokens(route, projection);
    let output_tokens = value
        .and_then(|value| {
            route
                .ctx
                .adapter
                .usage_codec()
                .estimate_fallback_output(value)
        })
        .unwrap_or(0);
    Some(estimated_external_usage_from_parts_with_adapter(
        route.ctx.adapter,
        request_input_tokens,
        output_tokens,
        projection,
        true,
    ))
}

#[cfg(test)]
pub(super) fn estimated_external_usage_from_parts(
    request_input_tokens: i32,
    output_tokens: i32,
    projection: Option<&ExternalUsageProjectionContext>,
    commit_cache_state: bool,
) -> EstimatedExternalUsage {
    estimated_external_usage_from_parts_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        request_input_tokens,
        output_tokens,
        projection,
        commit_cache_state,
    )
}

pub(super) fn estimated_external_usage_from_parts_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    request_input_tokens: i32,
    output_tokens: i32,
    projection: Option<&ExternalUsageProjectionContext>,
    commit_cache_state: bool,
) -> EstimatedExternalUsage {
    let raw = CacheUsage {
        total_input_tokens: request_input_tokens.max(0),
        input_tokens: request_input_tokens.max(0),
        output_tokens: output_tokens.max(0),
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    };
    let mut usage_value = serde_json::json!({});
    let _ = adapter
        .usage_codec()
        .write_usage_value(&mut usage_value, raw);
    if let Some(projected) = project_usage_value_with_adapter(
        adapter,
        &mut usage_value,
        projection,
        commit_cache_state,
        None,
    ) {
        return EstimatedExternalUsage {
            request_input_tokens: projected.request_input_tokens,
            raw,
            shaped: projected.shaped,
            reported: projected.reported,
            projected: true,
        };
    }
    EstimatedExternalUsage {
        request_input_tokens: request_input_tokens.max(0),
        raw,
        shaped: raw,
        reported: raw,
        projected: false,
    }
}

impl DispatchManager {
    pub(super) async fn forward_prepared_once(
        &self,
        pool: &Account,
        route: &DispatchRequest,
        lease: AccountLease,
        config: &AccountsConfig,
        prepared: PreparedExternalForwardRequest,
    ) -> Result<ExternalForwardResponse, ExternalForwardError> {
        let effective = pool.overrides.merge(config);
        let config = &effective;
        let PreparedExternalForwardRequest {
            request,
            outbound_model,
            outbound_body,
            known_tool_names,
            response_body_timeout_secs,
        } = prepared;
        if let Err(rejection) = route.ctx.budget.reserve(InferenceAttemptKind::Account, 0) {
            tracing::warn!(
                request_id = %route.ctx.request_id,
                error_id = %route.ctx.error_id,
                pool_id = pool.id,
                rejection = ?rejection,
                "shared inference attempt policy rejected external upstream send"
            );
            return Err(ExternalForwardError::dispatch_rejected(
                AccountError {
                    status: Some(StatusCode::SERVICE_UNAVAILABLE),
                    message: "inference request dispatch was not available".to_string(),
                    retryable: false,
                    auto_disable_reason: None,
                    cooldown: None,
                    protocol_error: None,
                    raw_upstream_error: None,
                },
                outbound_model,
                rejection,
            ));
        }
        if let Some(downstream) = route.early_commit.as_ref() {
            downstream.reset_attempt_usage();
        }
        #[allow(clippy::collapsible_if)]
        if crate::diagnostics::capture::is_active() {
            if let Some(built) = request.try_clone().and_then(|builder| builder.build().ok()) {
                crate::diagnostics::capture::record(
                    "external_upstream_request",
                    Some(&route.ctx.request_id),
                    || {
                        serde_json::json!({
                            "poolId": pool.id,
                            "endpoint": route.ctx.endpoint,
                            "outboundModel": outbound_model,
                            "method": built.method().as_str(),
                            "url": built.url().as_str(),
                            "headers": crate::diagnostics::capture::http_headers_json(built.headers()),
                            "body": crate::diagnostics::capture::body_json(&outbound_body),
                        })
                    },
                );
            }
        }
        let upstream_header_started_at = Instant::now();
        let response = tokio::select! {
            response = request.send() => {
                route.ctx.budget.record_upstream_header_wait(
                    upstream_header_started_at.elapsed(),
                );
                response.map_err(|err| {
                    tracing::warn!(
                        request_id = %route.ctx.request_id,
                        error_id = %route.ctx.error_id,
                        pool_id = pool.id,
                        error_class = %sanitized_external_network_error("request send failed", &err),
                        "account request send failed"
                    );
                    ExternalForwardError::new(
                        AccountError {
                            status: None,
                            message: sanitized_external_network_error("request send failed", &err),
                            retryable: true,
                            auto_disable_reason: None,
                            cooldown: Some((
                                Duration::from_secs(
                                    config.network_error_cooldown_secs.max(1),
                                ),
                                "network_error".to_string(),
                            )),
                            protocol_error: None,
                            raw_upstream_error: None,
                        },
                        outbound_model.clone(),
                    )
                })?
            },
            _ = lease.wait_until_lost() => {
                return Err(account_lease_lost_forward_error(outbound_model.clone()));
            }
            _ = async {
                match route.early_commit.as_ref() {
                    Some(downstream) => downstream.wait_downstream_closed().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                return Err(external_early_commit_downstream_gone_error(outbound_model.clone()));
            }
        };

        let status = response.status();
        crate::diagnostics::capture::record(
            "external_upstream_response",
            Some(&route.ctx.request_id),
            || {
                serde_json::json!({
                    "poolId": pool.id,
                    "status": status.as_u16(),
                    "httpVersion": format!("{:?}", response.version()),
                    "headerWaitMs": upstream_header_started_at.elapsed().as_millis() as u64,
                    "headers": crate::diagnostics::capture::http_headers_json(response.headers()),
                })
            },
        );
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = tokio::select! {
                body = response_bytes_with_limit_and_body_timeout(
                    response,
                    response_body_timeout_secs,
                    ACCOUNT_ERROR_RESPONSE_MAX_BYTES,
                ) => body.map_err(|err| external_response_body_read_error(
                    err,
                    status,
                    ACCOUNT_ERROR_RESPONSE_MAX_BYTES,
                    outbound_model.clone(),
                ))?,
                _ = lease.wait_until_lost() => {
                    return Err(account_lease_lost_forward_error(outbound_model.clone()));
                }
            };
            crate::diagnostics::capture::record(
                "upstream_error_body",
                Some(&route.ctx.request_id),
                || {
                    serde_json::json!({
                        "phase": "external",
                        "poolId": pool.id,
                        "status": status.as_u16(),
                        "body": crate::diagnostics::capture::body_json(&body),
                    })
                },
            );
            return Err(ExternalForwardError::new(
                errors::classify_external_error_with_adapter(
                    route.ctx.adapter,
                    status,
                    body,
                    headers,
                    config,
                ),
                outbound_model.clone(),
            ));
        }
        let response_headers = response.headers().clone();
        let status = response.status();
        let response_is_stream = route.is_stream();
        if response_is_stream {
            if success_response_headers_look_like_html(&response_headers) {
                return Err(ExternalForwardError::new(
                    success_protocol_error(
                        &response_headers,
                        None,
                        config,
                        "model endpoint returned an HTML response for a streaming request",
                    ),
                    outbound_model.clone(),
                ));
            }
            route
                .latency_trace
                .mark_upstream_header(route.ctx.started_at());
            let mut body_stream = response.bytes_stream();
            let upstream_chunk_index =
                crate::diagnostics::capture::is_active().then(|| Arc::new(AtomicU64::new(0)));
            let stream_plan = ExternalStreamProcessingPlan::for_pool_with_adapter(
                route.ctx.adapter,
                pool,
                config,
            );
            let client_model: Option<Arc<str>> = route.client_model.as_deref().map(Arc::from);
            let projection_context = build_external_usage_projection_context(
                route,
                pool,
                config.usage_projection_uplift_percent,
                config.usage_projection_cost_floor_enabled,
                config.usage_projection_cost_floor_margin_percent,
                config.usage_projection_output_uplift_min_tokens,
                config.usage_projection_output_uplift_percent,
            );
            let stream_idle_timeout = (config.stream_idle_timeout_secs > 0)
                .then(|| Duration::from_secs(config.stream_idle_timeout_secs));
            let stream_usage_projection = projection_context.clone();
            let usage_capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
                platform: route.ctx.adapter.platform(),
                stream_response_mode: Some(stream_plan.response_mode),
                zero_usage_repair: zero_usage_repair::ZeroUsageRepairContext::for_attempt(
                    route,
                    pool,
                    projection_context.as_ref(),
                ),
                ..ExternalUsageCapture::default()
            }));
            let stream_usage_capture = usage_capture.clone();
            let latency_trace = route.latency_trace.clone();
            let early_commit_downstream = route.early_commit.clone();
            let route_started_at = route.ctx.started_at();
            let stream_error_mask = Arc::new(ExternalStreamErrorMask {
                request_id: route.ctx.request_id.clone(),
                error_id: route.ctx.error_id.clone(),
                pool_id: pool.id,
                pool_name: pool.name.clone(),
            });
            let transcript_state = Arc::new(SyncMutex::new(
                route.features.history_sanitize_enabled.then(|| {
                    ExternalAnthropicTranscriptState::new_with_adapter(
                        route.ctx.adapter,
                        known_tool_names.iter().cloned(),
                        Some(route.ctx.request_id.clone()),
                        Some(route.ctx.error_id.clone()),
                    )
                }),
            ));
            let mut prefix = Vec::<u8>::new();
            let mut prefix_facts = crate::dispatch::chunk_facts::DownstreamChunkFacts::default();
            let mut buffer = Vec::<u8>::new();
            let mut last_chunk_at = Instant::now();
            let stream_keepalive_interval = account_stream_keepalive_interval(stream_idle_timeout);
            let allows_keepalive = route
                .ctx
                .adapter
                .stream_semantics()
                .allows_keepalive(&route.ctx.facts);
            let capture_request_id = upstream_chunk_index
                .as_ref()
                .map(|_| route.ctx.request_id.clone());
            let capture_pool_id = pool.id;
            if let Some(downstream) = route.early_commit.as_ref() {
                last_chunk_at = match Box::pin(early_commit_route::pre_read_early_commit(
                    downstream,
                    &mut body_stream,
                    &mut buffer,
                    &mut prefix,
                    &mut prefix_facts,
                    &lease,
                    route,
                    pool,
                    config,
                    projection_context.as_ref(),
                    &usage_capture,
                    stream_plan,
                    stream_error_mask.as_ref(),
                    &transcript_state,
                    stream_idle_timeout,
                    &outbound_model,
                    upstream_chunk_index.as_deref(),
                ))
                .await
                {
                    Ok(early_commit_route::EarlyCommitPreRead::Committed(last_chunk_at)) => {
                        last_chunk_at
                    }
                    Ok(early_commit_route::EarlyCommitPreRead::DownstreamGone) => {
                        drop(lease);
                        return Err(external_early_commit_downstream_gone_error(
                            outbound_model.clone(),
                        ));
                    }
                    Err(err) => {
                        drop(lease);
                        return Err(err);
                    }
                };
            } else if effective_account_pre_output_stream_retry_enabled(pool, config) {
                last_chunk_at = match pre_read_external_stream_before_commit(
                    &mut body_stream,
                    &mut buffer,
                    &mut prefix,
                    &mut prefix_facts,
                    &lease,
                    route,
                    pool,
                    config,
                    projection_context.as_ref(),
                    &usage_capture,
                    stream_plan,
                    stream_error_mask.as_ref(),
                    &transcript_state,
                    stream_idle_timeout,
                    &outbound_model,
                    upstream_chunk_index.as_deref(),
                )
                .await
                {
                    Ok(last_chunk_at) => last_chunk_at,
                    Err(err) => {
                        drop(lease);
                        return Err(err);
                    }
                };
            }
            // cctest 100 switches, opt-in per account: `fillMessageShape` feeds
            // `stream_structure`, `substituteThinkingSignature` feeds `signature_proto`,
            // `degradeDocumentBlocks` feeds `doc_recognition` (wired in transport.rs).
            let normalize_sse_framing = pool.overrides.normalize_sse_framing.unwrap_or(false);
            let fill_message_shape = pool.overrides.fill_message_shape.unwrap_or(false);
            let identity_guard = pool.overrides.identity_guard.unwrap_or(false);
            let substitute_signature = pool.overrides.substitute_thinking_signature == Some(true);
            let signature_state = substitute_signature.then(|| {
                crate::platform::registry::compat::ThinkingSignatureState::new(
                    client_model.as_deref().unwrap_or(&pool.name),
                )
                .with_synthesis()
            });
            let identity_scrubber = identity_guard.then(|| {
                std::sync::Arc::new(std::sync::Mutex::new(
                    crate::platform::registry::compat::IdentityStreamScrubber::new(
                        client_model.as_deref().unwrap_or_default(),
                    ),
                ))
            });
            let strip_antml = pool.overrides.strip_antml_namespace == Some(true);
            let stop_sequences =
                crate::platform::registry::compat::request_stop_sequences(&route.raw_body);
            let usage_tally = std::sync::Arc::new(std::sync::Mutex::new(
                crate::platform::registry::compat::StreamUsageState::with_compat(
                    strip_antml,
                    stop_sequences.clone(),
                ),
            ));
            let stream = futures::stream::unfold(
                (
                    Some(body_stream),
                    (!prefix.is_empty()).then_some(prefix),
                    buffer,
                    Some(lease),
                    last_chunk_at,
                    Instant::now(),
                    false,
                    signature_state,
                ),
                move |(
                    mut body_stream,
                    mut prefix,
                    mut buffer,
                    mut lease,
                    mut last_chunk_at,
                    mut last_keepalive_at,
                    finished,
                    mut signature_state,
                )| {
                    let identity_scrubber = identity_scrubber.clone();
                    let usage_tally = usage_tally.clone();
                    let projection_context = projection_context.clone();
                    let usage_capture = usage_capture.clone();
                    let latency_trace = latency_trace.clone();
                    let stream_error_mask = stream_error_mask.clone();
                    let transcript_state = transcript_state.clone();
                    let client_model = client_model.clone();
                    let early_commit_downstream = early_commit_downstream.clone();
                    let upstream_chunk_index = upstream_chunk_index.clone();
                    let capture_request_id = capture_request_id.clone();
                    async move {
                        let normalize = |bytes: Vec<u8>| -> Vec<u8> {
                            if normalize_sse_framing {
                                crate::platform::registry::compat::normalize_sse_framing(&bytes)
                            } else {
                                bytes
                            }
                        };
                        if finished {
                            return None;
                        }
                        if let Some(prefix_chunk) = prefix.take().filter(|chunk| !chunk.is_empty())
                        {
                            last_keepalive_at = Instant::now();
                            let original_prefix_len = prefix_chunk.len();
                            let mut prefix_chunk = normalize(prefix_chunk);
                            if let Some(state) = signature_state.as_mut() {
                                prefix_chunk = state.rewrite(&prefix_chunk);
                            }
                            if fill_message_shape {
                                let mut guard = identity_scrubber
                                    .as_ref()
                                    .map(|cell| cell.lock().expect("identity scrubber"));
                                prefix_chunk = {
                                    let mut tally = usage_tally.lock().expect("usage tally");
                                    crate::platform::registry::compat::normalize_stream_usage_with(
                                        &prefix_chunk,
                                        guard.as_deref_mut(),
                                        &mut tally,
                                    )
                                };
                            }
                            if prefix_chunk.len() != original_prefix_len {
                                prefix_facts.byte_len = prefix_facts
                                    .byte_len
                                    .saturating_sub(original_prefix_len as u64)
                                    .saturating_add(prefix_chunk.len() as u64);
                            }
                            usage_capture.lock().downstream_chunks.publish(prefix_facts);
                            return Some((
                                Ok(Bytes::from(prefix_chunk)),
                                (
                                    body_stream,
                                    None,
                                    buffer,
                                    lease,
                                    last_chunk_at,
                                    last_keepalive_at,
                                    false,
                                    signature_state,
                                ),
                            ));
                        }
                        // 一次轮询里缓冲只往后追加：没找到完整事件之后，只扫新到的部分。
                        let mut scanner = crate::dispatch::sse::SseEventScanner::default();
                        let max_event_bytes = super::stream_runtime::max_sse_event_buffer_bytes(
                            stream_plan.adapter(),
                        );
                        loop {
                            let mut projected = drain_sse_batch_with_scanner(
                                &mut scanner,
                                early_commit_downstream.as_deref(),
                                &mut buffer,
                                projection_context.as_ref(),
                                Some(&usage_capture),
                                Some(stream_error_mask.as_ref()),
                                stream_plan,
                                transcript_state.lock().as_mut(),
                                client_model.as_deref(),
                            );
                            if !projected.bytes.is_empty() {
                                if normalize_sse_framing {
                                    projected.bytes =
                                        normalize(std::mem::take(&mut projected.bytes));
                                    projected.events = reparse_stream_batch(&projected.bytes);
                                }
                                if let Some(state) = signature_state.as_mut() {
                                    let rewritten = state.rewrite(&projected.bytes);
                                    if rewritten != projected.bytes {
                                        projected.bytes = rewritten;
                                        projected.events = reparse_stream_batch(&projected.bytes);
                                    }
                                }
                                if fill_message_shape {
                                    let mut guard = identity_scrubber
                                        .as_ref()
                                        .map(|cell| cell.lock().expect("identity scrubber"));
                                    let rewritten = {
                                        let mut tally = usage_tally.lock().expect("usage tally");
                                        crate::platform::registry::compat::normalize_stream_usage_with(
                                            &projected.bytes,
                                            guard.as_deref_mut(),
                                            &mut tally,
                                        )
                                    };
                                    if rewritten != projected.bytes {
                                        projected.bytes = rewritten;
                                        projected.events = reparse_stream_batch(&projected.bytes);
                                    }
                                }
                                let finished = super::stream_runtime::stream_batch_ends_after_error(
                                    stream_plan.adapter(),
                                    &projected,
                                );
                                if finished {
                                    body_stream.take();
                                    lease.take();
                                    buffer.clear();
                                }
                                last_keepalive_at = Instant::now();
                                usage_capture.lock().downstream_chunks.publish(
                                    summarize_stream_batch_with_adapter(
                                        stream_plan.adapter(),
                                        &projected,
                                    ),
                                );
                                return Some((
                                    Ok(Bytes::from(projected.bytes)),
                                    (
                                        body_stream,
                                        None,
                                        buffer,
                                        lease,
                                        last_chunk_at,
                                        last_keepalive_at,
                                        finished,
                                        signature_state,
                                    ),
                                ));
                            }
                            tokio::select! {
                                biased;
                                chunk = body_stream.as_mut().expect("active upstream stream").next() => {
                                    match chunk {
                                        Some(Ok(chunk)) => {
                                            record_external_upstream_chunk(
                                                capture_request_id.as_deref(),
                                                capture_pool_id,
                                                upstream_chunk_index.as_deref(),
                                                &chunk,
                                            );
                                            latency_trace
                                                .mark_first_upstream_chunk(route_started_at);
                                            last_chunk_at = Instant::now();
                                            buffer.extend_from_slice(&chunk);
                                            let mut projected = drain_sse_batch_with_scanner(
                                                &mut scanner,
                                                early_commit_downstream.as_deref(),
                                                &mut buffer,
                                                projection_context.as_ref(),
                                                Some(&usage_capture),
                                                Some(stream_error_mask.as_ref()),
                                                stream_plan,
                                                transcript_state.lock().as_mut(),
                                                client_model.as_deref(),
                                            );
                                            if !projected.bytes.is_empty() {
                                                if normalize_sse_framing {
                                                    projected.bytes =
                                                        normalize(std::mem::take(&mut projected.bytes));
                                                    projected.events =
                                                        reparse_stream_batch(&projected.bytes);
                                                }
                                                if let Some(state) = signature_state.as_mut() {
                                                    let rewritten = state.rewrite(&projected.bytes);
                                                    if rewritten != projected.bytes {
                                                        projected.bytes = rewritten;
                                                        projected.events =
                                                            reparse_stream_batch(&projected.bytes);
                                                    }
                                                }
                                                if fill_message_shape {
                                                    let mut guard = identity_scrubber
                                                        .as_ref()
                                                        .map(|cell| cell.lock().expect("identity scrubber"));
                                                    let rewritten = {
                                                        let mut tally =
                                                            usage_tally.lock().expect("usage tally");
                                                        crate::platform::registry::compat::normalize_stream_usage_with(
                                                            &projected.bytes,
                                                            guard.as_deref_mut(),
                                                            &mut tally,
                                                        )
                                                    };
                                                    if rewritten != projected.bytes {
                                                        projected.bytes = rewritten;
                                                        projected.events =
                                                            reparse_stream_batch(&projected.bytes);
                                                    }
                                                }
                                                let finished = super::stream_runtime::stream_batch_ends_after_error(
                                                    stream_plan.adapter(), &projected,
                                                );
                                                if finished {
                                                    body_stream.take();
                                                    lease.take();
                                                    buffer.clear();
                                                }
                                                last_keepalive_at = Instant::now();
                                                usage_capture.lock().downstream_chunks.publish(summarize_stream_batch_with_adapter(stream_plan.adapter(), &projected));
                                                return Some((
                                                    Ok(Bytes::from(projected.bytes)),
                                                    (
                                                        body_stream,
                                                        None,
                                                        buffer,
                                                        lease,
                                                        last_chunk_at,
                                                        last_keepalive_at,
                                                        finished,
                                                        signature_state,
                                                    ),
                                                ));
                                            }
                                            if buffer.len() > max_event_bytes {
                                                let error_type = "api_error";
                                                tracing::warn!(
                                                    request_id = %stream_error_mask.request_id,
                                                    error_id = %stream_error_mask.error_id,
                                                    pool_id = stream_error_mask.pool_id,
                                                    pool_name = %stream_error_mask.pool_name,
                                                    buffered_bytes = buffer.len(),
                                                    max_buffered_bytes = max_event_bytes,
                                                    terminal_event = error_type,
                                                    "account stream event buffer exceeded limit"
                                                );
                                                drop(lease);
                                                let event = external_post_output_terminal_error_event_with_adapter(
                                                stream_plan.adapter(),
                                                    stream_error_mask.as_ref(),
                                                    error_type,
                                                    Some(&usage_capture),
                                                    "external stream event exceeded buffer limit",
                                                );
                                    publish_known_stream_event(&usage_capture, event.len());
                                                return Some((
                                                    Ok::<Bytes, std::io::Error>(Bytes::from(event)),
                                                    (
                                                        body_stream,
                                                        None,
                                                        Vec::new(),
                                                        None,
                                                        last_chunk_at,
                                                        last_keepalive_at,
                                                        true,
                                                        signature_state,
                                                    ),
                                                ));
                                            }
                                        }
                                        Some(Err(_)) => {
                                            let error_type = "overloaded_error";
                                            tracing::warn!(
                                                request_id = %stream_error_mask.request_id,
                                                error_id = %stream_error_mask.error_id,
                                                pool_id = stream_error_mask.pool_id,
                                                pool_name = %stream_error_mask.pool_name,
                                                error_class = "external_stream_read_error",
                                                terminal_event = error_type,
                                                "account stream read failed"
                                            );
                                            drop(lease);
                                            let event = external_post_output_terminal_error_event_with_adapter(
                                                stream_plan.adapter(),
                                                stream_error_mask.as_ref(),
                                                error_type,
                                                Some(&usage_capture),
                                                "external stream read error",
                                            );
                                    publish_known_stream_event(&usage_capture, event.len());
                                            return Some((
                                                Ok(Bytes::from(event)),
                                                (
                                                    body_stream,
                                                    None,
                                                    Vec::new(),
                                                    None,
                                                    last_chunk_at,
                                                    last_keepalive_at,
                                                    true,
                                                    signature_state,
                                                ),
                                            ));
                                        }
                                        None => {
                                            let mut tail = if buffer.is_empty()
                                                || !stream_plan.adapter().stream_semantics().allows_incomplete_eof_event()
                                            {
                                                crate::dispatch::stream::StreamBatch { events: Vec::new(), bytes: Vec::new() }
                                            } else {
                                                process_parsed_sse_event_with_plan_and_transcript(
                                                    crate::dispatch::sse::parse(Bytes::from(buffer)),
                                                    projection_context.as_ref(), Some(&usage_capture),
                                                    Some(stream_error_mask.as_ref()), stream_plan,
                                                    transcript_state.lock().as_mut(), client_model.as_deref(),
                                                )
                                            };
                                            {
                                                let mut transcript_state = transcript_state.lock();
                                                let finished = transcript_state.as_mut().map(|state| state.finish_batch())
                                                    .unwrap_or_else(|| crate::dispatch::stream::StreamBatch { events: Vec::new(), bytes: Vec::new() });
                                                if let Some(state) = transcript_state.as_mut() {
                                                    capture_external_transcript_fatal_error(state, Some(&usage_capture));
                                                }
                                                record_external_wire_debug_parsed_events(&finished.events, &finished.bytes,
                                                    Some(&usage_capture), stream_plan, ExternalWireDebugStreamSide::ProcessedDownstream);
                                                tail.bytes.extend(finished.bytes);
                                                tail.events.extend(finished.events);
                                            }
                                            let missing_terminal = super::stream_runtime::stream_eof_requires_error(
                                                stream_plan.adapter(), &usage_capture.lock(),
                                            );
                                            if missing_terminal {
                                                let event = external_post_output_terminal_error_event_with_adapter(
                                                    stream_plan.adapter(), stream_error_mask.as_ref(),
                                                    "overloaded_error", Some(&usage_capture),
                                                    "external stream ended before a terminal event",
                                                );
                                                tail.events.push(crate::dispatch::sse::parse(Bytes::from(event.clone())));
                                                tail.bytes.extend(event);
                                            }
                                            if fill_message_shape {
                                                let closed = {
                                                    let mut tally =
                                                        usage_tally.lock().expect("usage tally");
                                                    crate::platform::registry::compat::close_incomplete_stream(
                                                        &mut tally,
                                                    )
                                                };
                                                for event in closed {
                                                    let bytes = Bytes::from(event);
                                                    tail.events.push(crate::dispatch::sse::parse(
                                                        bytes.clone(),
                                                    ));
                                                    tail.bytes.extend(bytes);
                                                }
                                            }
                                            body_stream.take();
                                            if !tail.bytes.is_empty() {
                                                usage_capture.lock().downstream_chunks.publish(summarize_stream_batch_with_adapter(stream_plan.adapter(), &tail));
                                            }
                                            drop(lease);
                                            if tail.bytes.is_empty() {
                                                return None;
                                            }
                                            return Some((
                                                Ok(Bytes::from(tail.bytes)),
                                                (
                                                    body_stream,
                                                    None,
                                                    Vec::new(),
                                                    None,
                                                    last_chunk_at,
                                                    last_keepalive_at,
                                                    true,
                                                    signature_state,
                                                ),
                                            ));
                                        }
                                    }
                                }
                                _ = account_lease_lost(lease.as_ref()) => {
                                    let error_type = "overloaded_error";
                                    tracing::warn!(
                                        request_id = %stream_error_mask.request_id,
                                        error_id = %stream_error_mask.error_id,
                                        pool_id = stream_error_mask.pool_id,
                                        pool_name = %stream_error_mask.pool_name,
                                        terminal_event = error_type,
                                        "account lease coordination was lost"
                                    );
                                    drop(lease);
                                    let event = external_post_output_terminal_error_event_with_adapter(
                                                stream_plan.adapter(),
                                        stream_error_mask.as_ref(),
                                        error_type,
                                        Some(&usage_capture),
                                        "account lease coordination was lost",
                                    );
                                    publish_known_stream_event(&usage_capture, event.len());
                                    return Some((
                                        Ok(Bytes::from(event)),
                                        (
                                            body_stream,
                                            None,
                                            Vec::new(),
                                            None,
                                            last_chunk_at,
                                            last_keepalive_at,
                                            true,
                                            signature_state,
                                        ),
                                    ));
                                }
                                _ = account_stream_idle_deadline(last_chunk_at, stream_idle_timeout) => {
                                    drop(lease);
                                    let seconds = stream_idle_timeout
                                        .map(|timeout| timeout.as_secs())
                                        .unwrap_or_default();
                                    let error_type = "overloaded_error";
                                    tracing::warn!(
                                        request_id = %stream_error_mask.request_id,
                                        error_id = %stream_error_mask.error_id,
                                        pool_id = stream_error_mask.pool_id,
                                        pool_name = %stream_error_mask.pool_name,
                                        idle_timeout_secs = seconds,
                                        terminal_event = error_type,
                                        "model endpoint stream idle timeout"
                                    );
                                    let event = external_post_output_terminal_error_event_with_adapter(
                                                stream_plan.adapter(),
                                        stream_error_mask.as_ref(),
                                        error_type,
                                        Some(&usage_capture),
                                        &format!("model endpoint stream idle timeout after {seconds} seconds"),
                                    );
                                    publish_known_stream_event(&usage_capture, event.len());
                                    return Some((
                                        Ok(Bytes::from(event)),
                                        (
                                            body_stream,
                                            None,
                                            Vec::new(),
                                            None,
                                            last_chunk_at,
                                            last_keepalive_at,
                                            true,
                                            signature_state,
                                        ),
                                    ));
                                }
                                _ = account_stream_keepalive_deadline(
                                    last_keepalive_at,
                                    stream_keepalive_interval,
                                ), if allows_keepalive => {
                                    last_keepalive_at = Instant::now();
                                    let ping = Bytes::from_static(
                                        stream_plan.adapter().early_commit_protocol().keepalive_event(),
                                    );
                                    publish_known_stream_event(&usage_capture, ping.len());
                                    return Some((
                                        Ok(ping),
                                        (
                                            body_stream,
                                            None,
                                            buffer,
                                            lease,
                                            last_chunk_at,
                                            last_keepalive_at,
                                            false,
                                            signature_state,
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                },
            );
            let stream = Body::from_stream(stream);
            let mut builder = Response::builder().status(status);
            apply_forwarded_response_headers(
                &mut builder,
                &response_headers,
                &route.ctx.request_id,
                route.ctx.adapter,
            );
            disable_proxy_buffering_for_stream_response(&mut builder);
            let response = builder.body(stream).map_err(|err| {
                ExternalForwardError::new(
                    AccountError {
                        status: None,
                        message: format!("build external stream response failed: {}", err),
                        retryable: false,
                        auto_disable_reason: None,
                        cooldown: None,
                        protocol_error: None,
                        raw_upstream_error: None,
                    },
                    outbound_model.clone(),
                )
            })?;
            let response = super::stream_output::encode_response(
                response,
                route.ctx.adapter,
                &route.ctx.facts,
                stream_usage_capture.clone(),
                &route.ctx.request_id,
                &route.ctx.error_id,
            );
            Ok(ExternalForwardResponse {
                response,
                outbound_model,
                outbound_body,
                billing: None,
                downstream_stop_reason: None,
                stream_usage_capture: Some(stream_usage_capture),
                stream_usage_projection,
            })
        } else {
            let non_stream_max_bytes = route
                .ctx
                .adapter
                .non_stream_response_max_bytes()
                .unwrap_or(ACCOUNT_NON_STREAM_RESPONSE_MAX_BYTES);
            let bytes = tokio::select! {
                body = response_bytes_with_limit_and_body_timeout(
                    response,
                    response_body_timeout_secs,
                    non_stream_max_bytes,
                ) => body.map_err(|err| external_response_body_read_error(
                    err,
                    status,
                    non_stream_max_bytes,
                    outbound_model.clone(),
                ))?,
                _ = lease.wait_until_lost() => {
                    return Err(account_lease_lost_forward_error(outbound_model.clone()));
                }
            };
            if response_headers_look_like_sse(&response_headers)
                && serde_json::from_slice::<serde_json::Value>(&bytes).is_err()
            {
                return Err(ExternalForwardError::new(
                    success_protocol_error(
                        &response_headers,
                        Some(&bytes),
                        config,
                        "model endpoint returned an SSE response for a non-streaming request",
                    ),
                    outbound_model.clone(),
                ));
            }
            if success_response_looks_like_html(&response_headers, &bytes) {
                return Err(ExternalForwardError::new(
                    success_protocol_error(
                        &response_headers,
                        Some(&bytes),
                        config,
                        "model endpoint returned an HTML response for a non-streaming request",
                    ),
                    outbound_model.clone(),
                ));
            }
            if transport::success_response_looks_like_error_body_with_adapter(
                route.ctx.adapter,
                &bytes,
            ) {
                return Err(ExternalForwardError::new(
                    errors::classify_success_error_with_classifier(
                        route.ctx.adapter.error_classifier(),
                        status,
                        &bytes,
                        &response_headers,
                        config,
                    )
                    .unwrap_or_else(|| success_error_body_protocol_error(&bytes, config)),
                    outbound_model.clone(),
                ));
            }
            if !route
                .ctx
                .adapter
                .upstream_request()
                .non_stream_success_is_valid(&response_headers, &bytes)
            {
                return Err(ExternalForwardError::new(
                    success_protocol_error(
                        &response_headers,
                        Some(&bytes),
                        config,
                        "model endpoint returned an invalid success response",
                    ),
                    outbound_model.clone(),
                ));
            }
            route
                .latency_trace
                .mark_upstream_header(route.ctx.started_at());
            drop(lease);
            let projection_context = build_external_usage_projection_context(
                route,
                pool,
                config.usage_projection_uplift_percent,
                config.usage_projection_cost_floor_enabled,
                config.usage_projection_cost_floor_margin_percent,
                config.usage_projection_output_uplift_min_tokens,
                config.usage_projection_output_uplift_percent,
            );
            let upstream_body = bytes.clone();
            crate::diagnostics::capture::record(
                "external_upstream_body",
                Some(&route.ctx.request_id),
                || {
                    serde_json::json!({
                        "poolId": pool.id,
                        "status": status.as_u16(),
                        "body": crate::diagnostics::capture::body_json(&upstream_body),
                    })
                },
            );
            let projected = process_non_stream_response_usage_with_adapter(
                route.ctx.adapter,
                bytes,
                Some(route),
                projection_context.as_ref(),
                known_tool_names.iter().cloned(),
                zero_usage_repair::ZeroUsageRepairContext::for_attempt(
                    route,
                    pool,
                    projection_context.as_ref(),
                ),
            );
            account_usage_debug_non_stream_record(ExternalUsageDebugNonStreamRecordContext {
                config,
                route,
                pool,
                outbound_model: outbound_model.as_deref(),
                status,
                response_headers: &response_headers,
                outbound_body: &outbound_body,
                upstream_body: &upstream_body,
                projected: &projected,
            });
            account_wire_debug_non_stream_record(ExternalUsageDebugNonStreamRecordContext {
                config,
                route,
                pool,
                outbound_model: outbound_model.as_deref(),
                status,
                response_headers: &response_headers,
                outbound_body: &outbound_body,
                upstream_body: &upstream_body,
                projected: &projected,
            });
            if projected.protocol_contamination {
                return Err(ExternalForwardError::new(
                    external_protocol_contamination_error(config, route.ctx.adapter),
                    outbound_model.clone(),
                ));
            }
            let downstream_stop_reason = projected.usage_capture.downstream_stop_reason.clone();
            let billing = account_billing_from_capture(route, pool, projected.usage_capture);
            let mut builder = Response::builder().status(status);
            apply_forwarded_response_headers(
                &mut builder,
                &response_headers,
                &route.ctx.request_id,
                route.ctx.adapter,
            );
            let upstream_declared_sse = response_headers_look_like_sse(&response_headers);
            let downstream_body = match route.client_model.as_deref() {
                Some(model) => route
                    .ctx
                    .adapter
                    .response_model_rewriter()
                    .rewrite_body(projected.body, model),
                None => projected.body,
            };
            let downstream_body = if pool.overrides.fill_message_shape.unwrap_or(false) {
                crate::platform::registry::compat::fill_message_body(downstream_body)
            } else {
                downstream_body
            };
            let downstream_body = if pool.overrides.substitute_thinking_signature == Some(true) {
                crate::platform::registry::compat::substitute_thinking_signatures(downstream_body)
            } else {
                downstream_body
            };
            let downstream_body = if pool.overrides.fill_message_shape.unwrap_or(false)
                && !crate::platform::registry::compat::request_wants_thinking(&route.raw_body)
            {
                crate::platform::registry::compat::strip_unrequested_thinking(downstream_body)
            } else {
                downstream_body
            };
            let downstream_body = if pool.overrides.strip_antml_namespace == Some(true) {
                crate::platform::registry::compat::strip_antml_namespace(downstream_body)
            } else {
                downstream_body
            };
            let requested_stops =
                crate::platform::registry::compat::request_stop_sequences(&route.raw_body);
            let downstream_body = if requested_stops.is_empty() {
                downstream_body
            } else {
                crate::platform::registry::compat::apply_stop_sequences(
                    downstream_body,
                    &requested_stops,
                )
            };
            let downstream_body = if pool.overrides.identity_guard.unwrap_or(false) {
                crate::platform::registry::compat::scrub_identity(downstream_body)
            } else {
                downstream_body
            };
            crate::diagnostics::capture::record(
                "client_response",
                Some(&route.ctx.request_id),
                || {
                    serde_json::json!({
                        "kind": "external",
                        "poolId": pool.id,
                        "status": status.as_u16(),
                        "headers": crate::diagnostics::capture::http_headers_json(&response_headers),
                        "body": crate::diagnostics::capture::body_json(&downstream_body),
                    })
                },
            );
            let mut response =
                builder
                    .body(Body::from(downstream_body.clone()))
                    .map_err(|err| {
                        ExternalForwardError::new(
                            AccountError {
                                status: None,
                                message: format!("build external response failed: {}", err),
                                retryable: false,
                                auto_disable_reason: None,
                                cooldown: None,
                                protocol_error: None,
                                raw_upstream_error: None,
                            },
                            outbound_model.clone(),
                        )
                    })?;
            if upstream_declared_sse
                && serde_json::from_slice::<serde_json::Value>(&downstream_body).is_ok()
            {
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
            }
            Ok(ExternalForwardResponse {
                response,
                outbound_model,
                outbound_body,
                billing,
                downstream_stop_reason,
                stream_usage_capture: None,
                stream_usage_projection: projection_context,
            })
        }
    }
}
