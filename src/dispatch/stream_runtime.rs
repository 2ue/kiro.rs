//! 调度职责：stream_runtime。

use super::*;

pub(super) const ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES: usize = 1024 * 1024;

/// 上游流里单个事件（以及首个输出之前攒下的内容）最多缓冲多少字节：平台有自己的上限就用平台的。
pub(super) fn max_sse_event_buffer_bytes(
    adapter: &'static dyn crate::platform::PlatformAdapter,
) -> usize {
    adapter
        .stream_semantics()
        .max_event_bytes()
        .unwrap_or(ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES)
}

const ACCOUNT_STREAM_KEEPALIVE_INTERVAL_SECS: u64 = 5;

pub(super) const SAFE_EXTERNAL_STREAM_ERROR_EVENT: &str =
    "external upstream emitted an error event";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ExternalStreamProcessingPlan {
    pub(super) platform: crate::platform::Platform,
    pub(super) response_mode: StreamResponseMode,
    pub(super) mask_errors: bool,
    pub(super) capture_usage: bool,
    pub(super) usage_debug_enabled: bool,
    pub(super) usage_debug_max_body_bytes: usize,
    pub(super) wire_debug_enabled: bool,
    pub(super) wire_debug_max_body_bytes: usize,
}

impl ExternalStreamProcessingPlan {
    pub(super) fn adapter(self) -> &'static dyn crate::platform::PlatformAdapter {
        crate::platform::adapter(self.platform)
    }

    #[cfg(test)]
    pub(super) fn from_mode(response_mode: StreamResponseMode) -> Self {
        Self::from_mode_for_platform(response_mode, crate::platform::Platform::Claude)
    }

    fn from_mode_for_platform(
        response_mode: StreamResponseMode,
        platform: crate::platform::Platform,
    ) -> Self {
        match response_mode {
            StreamResponseMode::EventPassthrough => Self {
                platform,
                response_mode,
                mask_errors: true,
                capture_usage: true,
                usage_debug_enabled: false,
                usage_debug_max_body_bytes: 0,
                wire_debug_enabled: false,
                wire_debug_max_body_bytes: 0,
            },
        }
    }

    #[cfg(test)]
    pub(super) fn for_pool(pool: &Account, config: &AccountsConfig) -> Self {
        Self::for_pool_with_adapter(
            crate::platform::adapter(crate::platform::Platform::Claude),
            pool,
            config,
        )
    }

    pub(super) fn for_pool_with_adapter(
        adapter: &'static dyn crate::platform::PlatformAdapter,
        pool: &Account,
        config: &AccountsConfig,
    ) -> Self {
        let mut plan = Self::from_mode_for_platform(
            effective_account_stream_response_mode(pool, config),
            adapter.platform(),
        );
        if usage_debug_enabled(config) {
            plan.usage_debug_enabled = true;
            plan.usage_debug_max_body_bytes = usage_debug_max_body_bytes(config);
        }
        if wire_debug_enabled(config) {
            plan.wire_debug_enabled = true;
            plan.wire_debug_max_body_bytes = wire_debug_max_body_bytes(config);
        }
        plan
    }
}

pub(super) fn effective_account_stream_response_mode(
    pool: &Account,
    config: &AccountsConfig,
) -> StreamResponseMode {
    pool.stream_response_mode
        .unwrap_or(config.stream_response_mode)
}

pub(super) async fn account_stream_idle_deadline(
    last_chunk_at: Instant,
    idle_timeout: Option<Duration>,
) {
    if let Some(idle_timeout) = idle_timeout {
        tokio::time::sleep_until(last_chunk_at + idle_timeout).await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn account_stream_pre_output_hold_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

pub(super) async fn account_stream_keepalive_deadline(
    last_keepalive_at: Instant,
    keepalive_interval: Duration,
) {
    tokio::time::sleep_until(last_keepalive_at + keepalive_interval).await;
}

pub(super) fn account_stream_keepalive_interval(idle_timeout: Option<Duration>) -> Duration {
    match idle_timeout {
        Some(idle_timeout) => {
            let secs =
                (idle_timeout.as_secs() / 2).clamp(1, ACCOUNT_STREAM_KEEPALIVE_INTERVAL_SECS);
            Duration::from_secs(secs)
        }
        None => Duration::from_secs(ACCOUNT_STREAM_KEEPALIVE_INTERVAL_SECS),
    }
}

pub(super) fn record_external_upstream_chunk(
    request_id: Option<&str>,
    pool_id: u64,
    index: Option<&AtomicU64>,
    chunk: &Bytes,
) {
    if !crate::diagnostics::capture::is_active() {
        return;
    }
    let (Some(request_id), Some(index)) = (request_id, index) else {
        return;
    };
    let index = index.fetch_add(1, Ordering::Relaxed) + 1;
    crate::diagnostics::capture::record_upstream_frame(
        Some(request_id),
        Some(pool_id),
        index,
        chunk,
    );
    crate::diagnostics::capture::record("external_upstream_chunk", Some(request_id), || {
        match std::str::from_utf8(chunk) {
            Ok(text) => json!({
                "poolId": pool_id,
                "index": index,
                "text": text,
            }),
            Err(_) => json!({
                "poolId": pool_id,
                "index": index,
                "base64": crate::diagnostics::capture::base64_encode(chunk),
                "bytes": chunk.len(),
            }),
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn pre_read_external_stream_before_commit<S>(
    body_stream: &mut S,
    buffer: &mut Vec<u8>,
    prefix: &mut Vec<u8>,
    prefix_facts: &mut crate::dispatch::chunk_facts::DownstreamChunkFacts,
    lease: &AccountLease,
    route: &DispatchRequest,
    pool: &Account,
    config: &AccountsConfig,
    projection_context: Option<&ExternalUsageProjectionContext>,
    usage_capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    stream_plan: ExternalStreamProcessingPlan,
    stream_error_mask: &ExternalStreamErrorMask,
    transcript_state: &Arc<SyncMutex<Option<ExternalAnthropicTranscriptState>>>,
    stream_idle_timeout: Option<Duration>,
    outbound_model: &Option<String>,
    upstream_chunk_index: Option<&AtomicU64>,
) -> Result<Instant, ExternalForwardError>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    let mut last_chunk_at = Instant::now();
    let hold_deadline = route
        .stream_pre_output_hold
        .map(|hold| route.ctx.started_at() + hold);
    // With a first-output timeout the stream stays uncommitted until semantic output, so a pool
    // that only sends message_start/ping and then stalls is still replaced by another pool or
    // the local rescue path. Without it the hold window commits the buffered prefix and the
    // request can no longer fail over (production 2026-10-21: 451 external requests ended with
    // no output after 144–261 seconds).
    // Measured per attempt: a failover pool gets its own full window.
    let attempt_started_at = Instant::now();
    let first_output_deadline = (config.stream_first_output_timeout_secs > 0)
        .then(|| attempt_started_at + Duration::from_secs(config.stream_first_output_timeout_secs));
    let hold_deadline = hold_deadline.filter(|_| first_output_deadline.is_none());
    let max_event_bytes = max_sse_event_buffer_bytes(route.ctx.adapter);
    let mut scanner = crate::dispatch::sse::SseEventScanner::default();
    loop {
        while let Some((idx, delimiter_len)) = scanner.next_delimiter(buffer) {
            let end = idx + delimiter_len;
            let mut event =
                crate::dispatch::sse::parse(Bytes::from(buffer.drain(..end).collect::<Vec<_>>()));
            crate::dispatch::stream::prepare_joined(&mut event, route.ctx.adapter);
            let semantics = crate::dispatch::stream::inspect_parsed(&event, route.ctx.adapter);
            if semantics.is_error {
                tracing::warn!(
                    request_id = %route.ctx.request_id,
                    error_id = %route.ctx.error_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    "account stream emitted error event before downstream semantic output; retrying within account budget"
                );
                return Err(external_pre_output_stream_protocol_error(
                    SAFE_EXTERNAL_STREAM_ERROR_EVENT,
                    "stream_pre_output_error_event",
                    config,
                    outbound_model.clone(),
                ));
            }

            let commits_downstream = semantics.commits_pre_output;
            let batch = process_parsed_sse_event_with_plan_and_transcript(
                event,
                projection_context,
                Some(usage_capture),
                Some(stream_error_mask),
                stream_plan,
                transcript_state.lock().as_mut(),
                route.client_model.as_deref(),
            );
            prefix_facts.append_complete(summarize_stream_batch_with_adapter(
                stream_plan.adapter(),
                &batch,
            ));
            prefix.extend(batch.bytes);
            if prefix.len() > max_event_bytes {
                tracing::warn!(
                    request_id = %route.ctx.request_id,
                    error_id = %route.ctx.error_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    buffered_bytes = prefix.len(),
                    max_buffered_bytes = max_event_bytes,
                    "account pre-output stream prefix exceeded limit before commit"
                );
                return Err(external_pre_output_stream_protocol_error(
                    "external pre-output stream buffer exceeded limit",
                    "stream_pre_output_buffer_limit",
                    config,
                    outbound_model.clone(),
                ));
            }
            if commits_downstream {
                return Ok(last_chunk_at);
            }
        }

        if buffer.len() > max_event_bytes {
            tracing::warn!(
                request_id = %route.ctx.request_id,
                error_id = %route.ctx.error_id,
                pool_id = pool.id,
                pool_name = %pool.name,
                buffered_bytes = buffer.len(),
                max_buffered_bytes = max_event_bytes,
                "account pre-output stream event buffer exceeded limit"
            );
            return Err(external_pre_output_stream_protocol_error(
                "external pre-output stream event exceeded buffer limit",
                "stream_pre_output_buffer_limit",
                config,
                outbound_model.clone(),
            ));
        }

        tokio::select! {
            chunk = body_stream.next() => {
                match chunk {
                    Some(Ok(chunk)) => {
                        record_external_upstream_chunk(
                            Some(&route.ctx.request_id),
                            pool.id,
                            upstream_chunk_index,
                            &chunk,
                        );
                        route.latency_trace.mark_first_upstream_chunk(route.ctx.started_at());
                        last_chunk_at = Instant::now();
                        buffer.extend_from_slice(&chunk);
                    }
                    Some(Err(err)) => {
                        tracing::warn!(
                            request_id = %route.ctx.request_id,
                            error_id = %route.ctx.error_id,
                            pool_id = pool.id,
                            pool_name = %pool.name,
                            error_class = %sanitized_external_network_error("stream pre-output read failed", &err),
                            "account stream read failed before downstream semantic output"
                        );
                        return Err(external_pre_output_stream_network_error(
                            sanitized_external_network_error("stream pre-output read failed", &err),
                            config,
                            outbound_model.clone(),
                        ));
                    }
                    None => {
                        tracing::warn!(
                            request_id = %route.ctx.request_id,
                            error_id = %route.ctx.error_id,
                            pool_id = pool.id,
                            pool_name = %pool.name,
                            buffered_bytes = buffer.len(),
                            prefix_bytes = prefix.len(),
                            "account stream ended before downstream semantic output or terminal event"
                        );
                        return Err(external_pre_output_stream_protocol_error(
                            "external upstream ended stream before semantic output",
                            "stream_pre_output_eof",
                            config,
                            outbound_model.clone(),
                        ));
                    }
                }
            }
            _ = lease.wait_until_lost() => {
                return Err(account_lease_lost_forward_error(outbound_model.clone()));
            }
            // 与本地路径一致：保留窗口到期后不再静默等待首个语义输出。已缓冲的
            // message_start 先发给客户端，之后由提交后的流按间隔发送 ping，代价是放弃
            // 之后的首输出前换池。还没收到任何事件时没有可提交的内容，继续等待。
            _ = account_stream_pre_output_hold_deadline(hold_deadline), if !prefix.is_empty() => {
                tracing::info!(
                    request_id = %route.ctx.request_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    "account pre-output hold window elapsed; committing buffered events and starting keepalive"
                );
                return Ok(last_chunk_at);
            }
            _ = account_stream_pre_output_hold_deadline(first_output_deadline) => {
                let seconds = config.stream_first_output_timeout_secs;
                tracing::warn!(
                    request_id = %route.ctx.request_id,
                    error_id = %route.ctx.error_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    first_output_timeout_secs = seconds,
                    buffered_prefix_bytes = prefix.len(),
                    "account stream produced no semantic output before the first-output timeout; failing over"
                );
                return Err(external_pre_output_stream_network_error(
                    format!(
                        "model endpoint produced no semantic output within {} seconds",
                        seconds
                    ),
                    config,
                    outbound_model.clone(),
                ));
            }
            _ = account_stream_idle_deadline(last_chunk_at, stream_idle_timeout) => {
                let seconds = stream_idle_timeout
                    .map(|timeout| timeout.as_secs())
                    .unwrap_or_default();
                tracing::warn!(
                    request_id = %route.ctx.request_id,
                    error_id = %route.ctx.error_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    idle_timeout_secs = seconds,
                    "account stream idled before downstream semantic output"
                );
                return Err(external_pre_output_stream_network_error(
                    format!(
                        "model endpoint stream idle timeout before semantic output after {} seconds",
                        seconds
                    ),
                    config,
                    outbound_model.clone(),
                ));
            }
        }
    }
}

#[cfg(test)]
pub(super) fn rewrite_sse_event_usage(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(event) else {
        return event.to_vec();
    };
    let mut changed = false;
    let mut out = Vec::with_capacity(event.len());
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let line_ending = &line[trimmed_line_end.len()..];
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            out.extend_from_slice(line.as_bytes());
            continue;
        };
        let leading_ws_len = data.len().saturating_sub(data.trim_start().len());
        let (leading_ws, data_json) = data.split_at(leading_ws_len);
        let data_json = data_json.trim_end();
        if data_json == "[DONE]" {
            out.extend_from_slice(line.as_bytes());
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(data_json) else {
            out.extend_from_slice(line.as_bytes());
            continue;
        };
        let projected = process_usage_slots_in_sse_value(&mut value, projection, capture, true);
        if !projected.changed {
            out.extend_from_slice(line.as_bytes());
            continue;
        }
        changed = true;
        out.extend_from_slice(b"data:");
        out.extend_from_slice(leading_ws.as_bytes());
        out.extend_from_slice(
            serde_json::to_string(&value)
                .unwrap_or_else(|_| data_json.to_string())
                .as_bytes(),
        );
        out.extend_from_slice(line_ending.as_bytes());
    }
    if changed { out } else { event.to_vec() }
}

#[cfg(test)]
pub(super) fn capture_sse_event_usage(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) {
    let Ok(text) = std::str::from_utf8(event) else {
        return;
    };
    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        let data_json = data.trim();
        if data_json.is_empty() || data_json == "[DONE]" {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(data_json) else {
            continue;
        };
        let _ = process_usage_slots_in_sse_value(&mut value, projection, capture, false);
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct SseUsageProcessingResult {
    pub(super) changed: bool,
}

#[cfg(test)]
pub(super) fn usage_codec() -> &'static dyn crate::platform::usage::UsageCodec {
    crate::platform::adapter(crate::platform::Platform::Claude).usage_codec()
}

#[cfg(test)]
pub(super) fn process_usage_slots_in_sse_value(
    value: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    rewrite: bool,
) -> SseUsageProcessingResult {
    process_usage_slots_in_sse_value_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        value,
        projection,
        capture,
        rewrite,
    )
}

fn process_usage_slots_in_sse_value_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    value: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    rewrite: bool,
) -> SseUsageProcessingResult {
    let mut result = SseUsageProcessingResult::default();
    update_external_usage_capture_stop_reason(
        capture,
        adapter.stream_semantics().stop_reason(value),
    );
    let codec = adapter.usage_codec();
    let once = codec.stream_usage_commit_policy()
        == crate::platform::usage::StreamUsageCommitPolicy::OnceAfterTerminal;
    if once && let Some(capture) = capture {
        let terminal = adapter.stream_semantics().stop_reason(value).is_some();
        capture.lock().stream_usage.seen_terminal |= terminal;
    }
    for slot in codec.read_slots(value).values {
        if let Some(usage) = codec.slot_value_mut(value, slot.slot) {
            result.changed |= if let Some(capture) = capture.filter(|_| once) {
                process_attempt_usage_value(adapter, usage, projection, capture, rewrite)
            } else {
                process_single_usage_value(
                    adapter,
                    usage,
                    projection,
                    capture,
                    rewrite,
                    slot.commit == crate::common::contracts::upstream_usage::CommitKind::Commit,
                )
            };
        }
    }
    result
}

fn process_attempt_usage_value(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    usage: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    rewrite: bool,
) -> bool {
    let codec = adapter.usage_codec();
    let state = capture.lock().stream_usage;
    let normalized = codec.normalize(usage);
    let raw = normalized.usage;
    if let Some(committed) = state.committed {
        update_external_usage_capture(Some(capture), raw, None, None, false);
        return codec.write_usage_value(usage, committed.reported).is_some();
    }
    let response_output_estimate = external_usage_capture_output_estimate(Some(capture));
    let projected = project_usage_value_with_adapter(
        adapter,
        usage,
        projection,
        state.should_commit(),
        response_output_estimate,
    );
    update_external_usage_capture(Some(capture), raw, None, None, false);
    let (shaped, reported, projected_flag, changed) = if let Some(projected) = projected {
        update_external_usage_capture_request_input(
            Some(capture),
            Some(projected.request_input_tokens),
        );
        (
            Some(projected.shaped),
            Some(projected.reported),
            true,
            rewrite,
        )
    } else {
        (raw, raw, false, normalized.changed && rewrite)
    };
    if state.should_commit()
        && let (Some(shaped), Some(reported)) = (shaped, reported)
    {
        let mut capture = capture.lock();
        capture.shaped = Some(shaped);
        capture.reported = Some(reported);
        capture.projected = projected_flag;
        capture.stream_usage.committed = Some(super::capture::CommittedStreamUsage {
            shaped,
            reported,
            projected: projected_flag,
        });
    }
    changed
}

fn process_single_usage_value(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    usage: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    rewrite: bool,
    commit_cache_state: bool,
) -> bool {
    // Normalize OpenAI-compatible usage before projection/capture. Accounts
    // may return either Anthropic usage fields or prompt/completion token fields.
    // When rewriting is disabled this only changes the parsed event copy, not
    // the bytes forwarded to the downstream client.
    let normalized = adapter.usage_codec().normalize(usage);
    let raw_usage = normalized.usage;
    let response_output_estimate = external_usage_capture_output_estimate(capture);
    let Some(projected_usage) = project_usage_value_with_adapter(
        adapter,
        usage,
        projection,
        commit_cache_state,
        response_output_estimate,
    ) else {
        update_external_usage_capture(capture, raw_usage, raw_usage, raw_usage, false);
        return normalized.changed && rewrite;
    };
    update_external_usage_capture_request_input(
        capture,
        Some(projected_usage.request_input_tokens),
    );
    update_external_usage_capture(
        capture,
        raw_usage,
        Some(projected_usage.shaped),
        Some(projected_usage.reported),
        true,
    );
    rewrite
}

/// 首输出之后上游不可恢复（断流/idle 超时/lease 丢失/缓冲超限）时写给下游的终止事件。
/// overloaded_error 让 Claude Code 重试整个请求；缓冲超限用重试无用的 api_error。
#[cfg(test)]
pub(super) fn external_post_output_terminal_error_event(
    mask: &ExternalStreamErrorMask,
    error_type: &'static str,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    detail: &str,
) -> Vec<u8> {
    external_post_output_terminal_error_event_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        mask,
        error_type,
        capture,
        detail,
    )
}

pub(super) fn external_post_output_terminal_error_event_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    mask: &ExternalStreamErrorMask,
    error_type: &'static str,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    detail: &str,
) -> Vec<u8> {
    if let Some(capture) = capture {
        let mut capture = capture.lock();
        if capture.stream_error_message.is_none() {
            capture.stream_error_message = Some(detail.to_string());
        }
    }
    let renderer = adapter.error_renderer();
    let public = renderer.prepare_public_error(
        PublicError {
            status: renderer.stream_public_status(),
            error_type: error_type.to_string(),
            message: envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE.to_string(),
            headers: Vec::new(),
        },
        &mask.error_id,
        &mask.request_id,
    );
    renderer
        .render_stream_event(&public, Some(&mask.request_id))
        .to_vec()
}

#[cfg(test)]
pub(super) fn process_sse_event_with_plan(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
) -> Vec<u8> {
    process_sse_event_with_plan_and_transcript(
        event,
        projection,
        capture,
        stream_error_mask,
        plan,
        None,
        None,
    )
}

#[cfg(test)]
pub(super) fn process_sse_event_with_plan_and_transcript(
    event: &[u8],
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> Vec<u8> {
    process_parsed_sse_event_with_plan_and_transcript(
        crate::dispatch::sse::parse(Bytes::copy_from_slice(event)),
        projection,
        capture,
        stream_error_mask,
        plan,
        transcript_state,
        client_model,
    )
    .bytes
}

pub(super) fn process_parsed_sse_event_with_plan_and_transcript(
    mut event: crate::common::contracts::sse::ParsedSseEvent,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> crate::dispatch::stream::StreamBatch {
    if capture.is_some() && (plan.usage_debug_enabled || plan.wire_debug_enabled) {
        crate::dispatch::sse::ensure_lossy_diagnostics(&mut event, |data| {
            plan.adapter().stream_semantics().is_done_data(data)
        });
    }
    let mut observer = ExternalStreamObserver {
        projection,
        capture,
        stream_error_mask,
        plan,
    };
    let transform = transcript_state.map(|state| {
        state.parsed = true;
        state.transform.as_mut() as &mut dyn crate::platform::stream::StreamTransform
    });
    crate::dispatch::stream::process(
        event,
        plan.adapter(),
        &mut observer,
        transform,
        client_model,
    )
}

struct ExternalStreamObserver<'a> {
    pub(super) projection: Option<&'a ExternalUsageProjectionContext>,
    pub(super) capture: Option<&'a Arc<SyncMutex<ExternalUsageCapture>>>,
    pub(super) stream_error_mask: Option<&'a ExternalStreamErrorMask>,
    pub(super) plan: ExternalStreamProcessingPlan,
}

impl crate::dispatch::stream::StreamObserver for ExternalStreamObserver<'_> {
    fn observe_raw(&mut self, event: &crate::common::contracts::sse::ParsedSseEvent) {
        if let Some(capture) = self.capture
            && (self
                .plan
                .adapter()
                .usage_codec()
                .stream_usage_commit_policy()
                == crate::platform::usage::StreamUsageCommitPolicy::OnceAfterTerminal
                || self
                    .plan
                    .adapter()
                    .stream_semantics()
                    .requires_terminal_before_eof())
        {
            let terminal =
                crate::dispatch::stream::inspect_parsed(event, self.plan.adapter()).is_terminal;
            capture.lock().stream_usage.seen_terminal |= terminal;
        }
        if let Some(capture) = self.capture
            && let Some(value) = event.joined_value()
        {
            let codec = self.plan.adapter().usage_codec();
            let mut capture = capture.lock();
            capture.observe_raw_upstream_usage(codec, value);
            if codec.event_may_have_usage(&event.original) {
                capture
                    .upstream_usage
                    .apply_patch(codec.read_raw_response_patch(value));
            }
        }
        record_external_usage_debug_parsed_event(event, self.capture, self.plan);
        record_external_wire_debug_parsed_events(
            std::slice::from_ref(event),
            &event.original,
            self.capture,
            self.plan,
            ExternalWireDebugStreamSide::RawUpstream,
        );
    }
    fn repair_zero_usage(&mut self, event: &mut crate::common::contracts::sse::ParsedSseEvent) {
        if let Some(capture) = self.capture {
            zero_usage_repair::repair_parsed_event_with_adapter(
                self.plan.adapter(),
                event,
                capture,
            );
        }
    }
    fn mask_error(
        &mut self,
        event: &mut crate::common::contracts::sse::ParsedSseEvent,
    ) -> Option<crate::common::contracts::sse::ParsedSseEvent> {
        if !self.plan.mask_errors {
            return None;
        }
        let mask = self.stream_error_mask?;
        let adapter = self.plan.adapter();
        let bytes = crate::dispatch::sse::render(event);
        let malformed_json = event_has_malformed_json_data(event, adapter);
        if !malformed_json && !adapter.error_classifier().event_may_be_error(&bytes) {
            return None;
        }
        let explicit_error = event.valid_utf8
            && event.lines.iter().any(|line| {
                std::str::from_utf8(&event.original[line.body_range.clone()])
                    .ok()
                    .and_then(|line| line.strip_prefix("event:"))
                    .is_some_and(|name| {
                        adapter
                            .stream_semantics()
                            .inspect(crate::common::contracts::stream::ParsedStreamEvent {
                                explicit_event_name: Some(name.trim()),
                                explicit_error_event: false,
                                value: None,
                                done: false,
                            })
                            .is_error
                    })
            });
        if !(malformed_json
            || explicit_error
            || event.data_values().any(|(_, value)| {
                adapter
                    .error_classifier()
                    .stream_payload_is_error(explicit_error, value)
            })
            || (adapter.stream_semantics().uses_joined_data()
                && event.joined_value().is_some_and(|value| {
                    adapter
                        .error_classifier()
                        .stream_payload_is_error(explicit_error, value)
                })))
        {
            return None;
        }
        if let Some(capture) = self.capture {
            let mut capture = capture.lock();
            capture.stream_error_message.get_or_insert_with(|| {
                if malformed_json {
                    "external upstream emitted malformed JSON stream data".to_string()
                } else {
                    SAFE_EXTERNAL_STREAM_ERROR_EVENT.to_string()
                }
            });
            capture.raw_upstream_error.get_or_insert_with(|| {
                RawUpstreamError::from_bytes(
                    "account_stream",
                    Some(StatusCode::OK.as_u16()),
                    Some("text/event-stream"),
                    &bytes,
                )
            });
        }
        tracing::warn!(request_id = %mask.request_id, error_id = %mask.error_id,
            pool_id = mask.pool_id, pool_name = %mask.pool_name,
            error_class = if malformed_json {
                "external_stream_malformed_json"
            } else {
                "external_stream_error_event"
            }, "account stream error event masked");
        let renderer = adapter.error_renderer();
        let public = renderer.prepare_public_error(
            PublicError {
                status: renderer.stream_public_status(),
                error_type: "api_error".to_string(),
                message: envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE.to_string(),
                headers: Vec::new(),
            },
            &mask.error_id,
            &mask.request_id,
        );
        let value = adapter
            .error_renderer()
            .stream_error_value(&public, Some(&mask.request_id));
        let bytes = adapter
            .error_renderer()
            .render_stream_event(&public, Some(&mask.request_id));
        Some(crate::dispatch::sse::from_rendered_json(bytes, value))
    }
    fn process_usage(&mut self, value: &serde_json::Value) -> Option<serde_json::Value> {
        if self.projection.is_none()
            && !self.plan.capture_usage
            && self
                .plan
                .adapter()
                .usage_codec()
                .stream_usage_commit_policy()
                == crate::platform::usage::StreamUsageCommitPolicy::Stateless
        {
            return None;
        }
        if self
            .plan
            .adapter()
            .usage_codec()
            .read_slots(value)
            .values
            .is_empty()
        {
            update_external_usage_capture_stop_reason(
                self.capture,
                self.plan.adapter().stream_semantics().stop_reason(value),
            );
            return None;
        }
        let mut updated = value.clone();
        process_usage_slots_in_sse_value_with_adapter(
            self.plan.adapter(),
            &mut updated,
            self.projection,
            self.capture,
            self.projection.is_some(),
        )
        .changed
        .then_some(updated)
    }
    fn observe_model(&mut self, model: String) {
        if let Some(capture) = self.capture {
            capture.lock().upstream_response_model.get_or_insert(model);
        }
    }
    fn observe_fatal_error(&mut self, detail: String) {
        if let Some(capture) = self.capture {
            capture.lock().stream_error_message.get_or_insert(detail);
        }
    }
    fn observe_output(
        &mut self,
        events: &[crate::common::contracts::sse::ParsedSseEvent],
        bytes: &[u8],
    ) {
        record_external_wire_debug_parsed_events(
            events,
            bytes,
            self.capture,
            self.plan,
            ExternalWireDebugStreamSide::ProcessedDownstream,
        );
    }
    fn observe_output_estimate(&mut self, tokens: i32) {
        update_external_usage_capture_output_estimate(self.capture, tokens);
    }
}

fn event_has_malformed_json_data(
    event: &crate::common::contracts::sse::ParsedSseEvent,
    adapter: &'static dyn crate::platform::PlatformAdapter,
) -> bool {
    if !event.valid_utf8 {
        return false;
    }
    let semantics = adapter.stream_semantics();
    let data_lines = event
        .lines
        .iter()
        .filter(|line| !line.dropped)
        .filter_map(|line| {
            let data = line.data.as_ref()?;
            let text = std::str::from_utf8(&event.original[data.data_range.clone()]).ok()?;
            Some((text, text.trim(), data.value.as_ref()))
        })
        .collect::<Vec<_>>();
    if data_lines.is_empty() {
        return false;
    }
    if semantics.uses_joined_data() {
        let joined = data_lines
            .iter()
            .map(|(raw, _, _)| raw.strip_prefix(' ').unwrap_or(raw))
            .collect::<Vec<_>>()
            .join("\n");
        let joined = joined.trim();
        !joined.is_empty() && !semantics.is_done_data(joined) && event.joined_value().is_none()
    } else {
        let has_invalid_line = data_lines.iter().any(|(_, text, value)| {
            !text.is_empty() && !semantics.is_done_data(text) && value.is_none()
        });
        has_invalid_line && event.joined_value().is_none()
    }
}

#[cfg(test)]
pub(super) fn process_external_transcript_state(
    state: &mut ExternalAnthropicTranscriptState,
    event: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Vec<u8> {
    let output = state.process(event);
    capture_external_transcript_fatal_error(state, capture);
    output
}

#[cfg(test)]
pub(super) fn finish_external_transcript_state(
    state: &mut ExternalAnthropicTranscriptState,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Vec<u8> {
    let output = state.finish();
    capture_external_transcript_fatal_error(state, capture);
    output
}

pub(super) fn capture_external_transcript_fatal_error(
    state: &mut ExternalAnthropicTranscriptState,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) {
    if let Some((detail, capture)) = state.take_pending_fatal_error().zip(capture) {
        let mut capture = capture.lock();
        if capture.stream_error_message.is_none() {
            capture.stream_error_message = Some(detail);
        }
    }
}

#[cfg(test)]
pub(super) fn drain_sse_events(
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
) -> Vec<u8> {
    drain_sse_events_with_transcript(
        buffer,
        projection,
        capture,
        stream_error_mask,
        plan,
        None,
        None,
    )
}

/// 提交后流的 SSE 处理：普通模式等同 `drain_sse_events_with_transcript`；提前提交模式下额外
/// 丢弃重复的 message_start（下游已经收到过），并用上游真实 message_start 的输入侧用量补全
/// message_delta 缺失的字段（下游收到的 message_start 用量已清零）。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn drain_sse_events_for_downstream(
    early_commit: Option<&ExternalEarlyCommitDownstream>,
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> Vec<u8> {
    drain_sse_batch_for_downstream(
        early_commit,
        buffer,
        projection,
        capture,
        stream_error_mask,
        plan,
        transcript_state,
        client_model,
    )
    .bytes
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn drain_sse_batch_for_downstream(
    early_commit: Option<&ExternalEarlyCommitDownstream>,
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> crate::dispatch::stream::StreamBatch {
    drain_sse_batch_with_scanner(
        &mut crate::dispatch::sse::SseEventScanner::default(),
        early_commit,
        buffer,
        projection,
        capture,
        stream_error_mask,
        plan,
        transcript_state,
        client_model,
    )
}

/// 把缓冲里的完整事件逐个取出来处理。扫描进度记在调用方的 `scanner` 里：
/// 同一个缓冲反复追加、反复调用时，只扫新到的部分。
#[allow(clippy::too_many_arguments)]
pub(super) fn drain_sse_batch_with_scanner(
    scanner: &mut crate::dispatch::sse::SseEventScanner,
    early_commit: Option<&ExternalEarlyCommitDownstream>,
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    mut transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> crate::dispatch::stream::StreamBatch {
    let mut events = Vec::new();
    let mut out = Vec::new();
    let mut terminate_after_error = false;
    while let Some((idx, delimiter_len)) = scanner.next_delimiter(buffer) {
        let end = idx + delimiter_len;
        let event =
            crate::dispatch::sse::parse(Bytes::from(buffer.drain(..end).collect::<Vec<_>>()));
        let mut processed = process_parsed_sse_event_with_plan_and_transcript(
            event,
            projection,
            capture,
            stream_error_mask,
            plan,
            transcript_state.as_deref_mut(),
            client_model,
        );
        let protocol = plan.adapter().early_commit_protocol();
        if early_commit.is_some_and(|early| early.message_start_sent())
            && crate::dispatch::early_commit::is_start_batch(protocol, &processed.events)
        {
            continue;
        }
        if let Some(start) = early_commit.and_then(|early| early.upstream_start_usage()) {
            crate::dispatch::early_commit::backfill_final_usage_batch(
                protocol,
                &mut processed,
                &start,
            );
        }
        let stop = processed.terminate_after_error
            || stream_batch_ends_after_error(plan.adapter(), &processed);
        terminate_after_error |= stop;
        out.extend(processed.bytes);
        events.extend(processed.events);
        if stop {
            buffer.clear();
            break;
        }
    }
    crate::dispatch::stream::StreamBatch {
        events,
        bytes: out,
        terminate_after_error,
    }
}

pub(super) fn stream_batch_ends_after_error(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    batch: &crate::dispatch::stream::StreamBatch,
) -> bool {
    batch.terminate_after_error
        || (adapter.stream_semantics().stop_after_error_event()
            && batch
                .events
                .iter()
                .any(|event| crate::dispatch::stream::inspect_parsed(event, adapter).is_error))
}

pub(super) fn stream_eof_requires_error(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    capture: &ExternalUsageCapture,
) -> bool {
    adapter.stream_semantics().requires_terminal_before_eof()
        && !capture.stream_usage.seen_terminal
        && capture.stream_error_message.is_none()
}

#[cfg(test)]
pub(super) fn drain_sse_events_with_transcript(
    buffer: &mut Vec<u8>,
    projection: Option<&ExternalUsageProjectionContext>,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stream_error_mask: Option<&ExternalStreamErrorMask>,
    plan: ExternalStreamProcessingPlan,
    mut transcript_state: Option<&mut ExternalAnthropicTranscriptState>,
    client_model: Option<&str>,
) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(buffer) {
        let end = idx + delimiter_len;
        let event = buffer.drain(..end).collect::<Vec<u8>>();
        out.extend(process_sse_event_with_plan_and_transcript(
            &event,
            projection,
            capture,
            stream_error_mask,
            plan,
            transcript_state.as_deref_mut(),
            client_model,
        ));
    }
    out
}

pub(super) fn find_sse_event_delimiter(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|idx| (idx, 2));
    let crlf = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|idx| (idx, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[cfg(test)]
pub(super) fn project_usage_value(
    usage: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    commit_cache_state: bool,
    response_output_estimate: Option<i32>,
) -> Option<crate::shaping::projection::ProjectedExternalUsage> {
    project_usage_value_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        usage,
        projection,
        commit_cache_state,
        response_output_estimate,
    )
}

pub(super) fn project_usage_value_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    usage: &mut serde_json::Value,
    projection: Option<&ExternalUsageProjectionContext>,
    commit_cache_state: bool,
    response_output_estimate: Option<i32>,
) -> Option<crate::shaping::projection::ProjectedExternalUsage> {
    let projection = projection?;
    if projection.mode != UsageProjectionMode::CurrentPathPolicy {
        return None;
    }
    let (raw, output, has_cache_read) = adapter.usage_codec().projection_input(usage);
    let projected = crate::shaping::projection::project_usage(
        raw,
        output,
        has_cache_read,
        Some(projection),
        commit_cache_state,
        response_output_estimate,
    )?;
    adapter
        .usage_codec()
        .write_usage_value(usage, projected.reported)?;
    Some(projected)
}

pub(super) struct ExternalAnthropicTranscriptState {
    pub(super) transform: Box<dyn crate::platform::stream::StreamTransform>,
    pub(super) parsed: bool,
}

impl ExternalAnthropicTranscriptState {
    #[cfg(test)]
    pub(super) fn new(known_tool_names: impl IntoIterator<Item = String>) -> Self {
        Self::new_with_error_context(known_tool_names, None, None)
    }
    #[cfg(test)]
    pub(super) fn new_with_error_context(
        known_tool_names: impl IntoIterator<Item = String>,
        request_id: Option<String>,
        error_id: Option<String>,
    ) -> Self {
        Self::new_with_adapter(
            crate::platform::adapter(crate::platform::Platform::Claude),
            known_tool_names,
            request_id,
            error_id,
        )
    }

    pub(super) fn new_with_adapter(
        adapter: &'static dyn crate::platform::PlatformAdapter,
        known_tool_names: impl IntoIterator<Item = String>,
        request_id: Option<String>,
        error_id: Option<String>,
    ) -> Self {
        Self {
            parsed: false,
            transform: adapter.history_sanitizer(
                known_tool_names.into_iter().collect(),
                request_id,
                error_id,
            ),
        }
    }
    #[cfg(test)]
    pub(super) fn process(&mut self, event: &[u8]) -> Vec<u8> {
        self.transform.process(event)
    }
    #[cfg(test)]
    pub(super) fn finish(&mut self) -> Vec<u8> {
        if self.parsed {
            self.transform
                .finish_parsed()
                .iter_mut()
                .flat_map(|event| crate::dispatch::sse::render(event).to_vec())
                .collect()
        } else {
            self.transform.finish()
        }
    }
    pub(super) fn finish_batch(&mut self) -> crate::dispatch::stream::StreamBatch {
        self.parsed = true;
        let mut events = self.transform.finish_parsed();
        let bytes = events
            .iter_mut()
            .flat_map(|event| crate::dispatch::sse::render(event).to_vec())
            .collect();
        crate::dispatch::stream::StreamBatch {
            events,
            bytes,
            terminate_after_error: false,
        }
    }
    pub(super) fn take_pending_fatal_error(&mut self) -> Option<String> {
        self.transform.take_pending_fatal_error()
    }
}

#[cfg(test)]
pub(super) fn external_stream_chunk_has_first_output(chunk: &Bytes) -> bool {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .stream_semantics()
        .has_first_output_chunk(chunk)
}

#[cfg(test)]
pub(super) fn count_external_stream_events_before_first_output(chunk: &Bytes) -> u32 {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .stream_semantics()
        .count_events_before_first_output(chunk)
}

#[cfg(test)]
pub(super) fn estimate_external_stream_output_tokens(chunk: &Bytes) -> i32 {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .stream_semantics()
        .estimate_output_chunk(chunk)
}

#[cfg(test)]
pub(super) fn external_stream_chunk_has_terminal_event(chunk: &Bytes) -> bool {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .stream_semantics()
        .has_terminal_event_chunk(chunk)
}

#[cfg(test)]
pub(super) fn external_sse_event_commits_pre_output_stream(event: &[u8]) -> bool {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .stream_semantics()
        .commits_pre_output_event(event)
}

#[cfg(test)]
fn external_stop_reason_from_value(value: &serde_json::Value) -> Option<String> {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .stream_semantics()
        .stop_reason(value)
}

pub(super) fn summarize_stream_batch_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    batch: &crate::dispatch::stream::StreamBatch,
) -> crate::dispatch::chunk_facts::DownstreamChunkFacts {
    crate::dispatch::stream::summarize_yielded_chunk(&batch.events, &batch.bytes, adapter)
}

pub(super) fn publish_known_stream_event(
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    byte_len: usize,
) {
    capture
        .lock()
        .downstream_chunks
        .publish(crate::dispatch::chunk_facts::DownstreamChunkFacts {
            byte_len: byte_len as u64,
            complete_events: 1,
            ..Default::default()
        });
}

#[cfg(test)]
mod gemini_stream_lifecycle_tests {
    use super::*;
    use crate::platform::{Platform, adapter};
    use serde_json::{Value, json};

    fn capture() -> Arc<SyncMutex<ExternalUsageCapture>> {
        Arc::new(SyncMutex::new(ExternalUsageCapture {
            platform: Platform::Gemini,
            ..Default::default()
        }))
    }

    fn projection() -> ExternalUsageProjectionContext {
        use crate::shaping::{
            creation_control::PromptCacheCreationController,
            projection::ExternalUsageProjectionState,
            tracker::{PromptCacheBounds, PromptCacheTracker},
        };
        ExternalUsageProjectionContext {
            platform: Platform::Gemini,
            mode: UsageProjectionMode::CurrentPathPolicy,
            capabilities: adapter(Platform::Gemini).usage_capabilities(),
            raw_input_tokens: 100,
            cache_state_enabled: false,
            credential_key: None,
            model: "gemini-synthetic".into(),
            simulated_usage: None,
            reported_policy: None,
            scope: None,
            prompt_cache: Arc::new(PromptCacheTracker::default()),
            prompt_cache_profile: None,
            prefix_tool_prompt_cache_plan: None,
            stable_segment_prompt_cache_plan: None,
            stable_segment_cache_policy: None,
            prompt_cache_target_read_ratio: 0.0,
            prompt_cache_bounds: PromptCacheBounds::default(),
            prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
            prompt_cache_creation_control: Default::default(),
            pricing_catalog: Arc::new(crate::billing::catalog::PricingCatalog::default()),
            uplift_percent: 0,
            cost_floor_enabled: false,
            cost_floor_margin_percent: 0,
            output_uplift_min_tokens: 0,
            output_uplift_percent: 0,
            prefix_tool_plus: None,
            bounded_final_caps: false,
            bounded_seed: 0,
            cache_hit_shaping_policy: Default::default(),
            cache_ttl_mode: Default::default(),
            request_cache_ttl: crate::common::contracts::usage::RequestCacheTtl(None),
            state: Arc::new(SyncMutex::new(ExternalUsageProjectionState::default())),
        }
    }

    #[test]
    fn gemini_projection_previews_do_not_commit_and_duplicate_usage_reuses_final_result() {
        let capture = capture();
        let projection = projection();
        let mut preview =
            json!({"usageMetadata":{"promptTokenCount":900,"candidatesTokenCount":50}});
        process_usage_slots_in_sse_value_with_adapter(
            adapter(Platform::Gemini),
            &mut preview,
            Some(&projection),
            Some(&capture),
            true,
        );
        assert!(capture.lock().reported.is_none());
        assert!(capture.lock().stream_usage.committed.is_none());
        let mut final_value = json!({"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":8,"candidatesTokenCount":2}});
        process_usage_slots_in_sse_value_with_adapter(
            adapter(Platform::Gemini),
            &mut final_value,
            Some(&projection),
            Some(&capture),
            true,
        );
        let committed = capture.lock().stream_usage.committed.unwrap();
        assert!(committed.projected);
        assert_eq!(committed.reported.input_tokens, 100);
        assert_eq!(committed.reported.output_tokens, 2);
        let mut duplicate =
            json!({"usageMetadata":{"promptTokenCount":3000,"candidatesTokenCount":4000}});
        process_usage_slots_in_sse_value_with_adapter(
            adapter(Platform::Gemini),
            &mut duplicate,
            Some(&projection),
            Some(&capture),
            true,
        );
        assert_eq!(duplicate["usageMetadata"]["promptTokenCount"], 100);
        assert_eq!(duplicate["usageMetadata"]["candidatesTokenCount"], 2);
        assert_eq!(capture.lock().reported, Some(committed.reported));
        assert_eq!(capture.lock().shaped, Some(committed.shaped));
    }

    fn event(value: Value, capture: &Arc<SyncMutex<ExternalUsageCapture>>) -> Value {
        let wire = format!("data: {value}\n\n");
        let plan = ExternalStreamProcessingPlan::from_mode_for_platform(
            StreamResponseMode::EventPassthrough,
            Platform::Gemini,
        );
        let mut batch = process_parsed_sse_event_with_plan_and_transcript(
            crate::dispatch::sse::parse(Bytes::from(wire)),
            None,
            Some(capture),
            None,
            plan,
            None,
            None,
        );
        crate::dispatch::sse::ensure_joined(&mut batch.events[0]);
        batch.events[0].joined_value().unwrap().clone()
    }

    #[test]
    fn gemini_terminal_without_usage_commits_next_usage_and_freezes_passthrough_ledger() {
        let capture = capture();
        event(
            json!({"usageMetadata":{"promptTokenCount":900,"candidatesTokenCount":900}}),
            &capture,
        );
        assert!(capture.lock().reported.is_none());
        assert!(capture.lock().stream_usage.committed.is_none());
        event(json!({"candidates":[{"finishReason":"STOP"}]}), &capture);
        assert!(capture.lock().stream_usage.seen_terminal);
        event(
            json!({"usageMetadata":{"promptTokenCount":10,"cachedContentTokenCount":2,"candidatesTokenCount":3}}),
            &capture,
        );
        let first = capture.lock().stream_usage.committed.unwrap();
        assert_eq!(first.reported.input_tokens, 8);
        assert_eq!(first.reported.output_tokens, 3);
        assert_eq!(first.reported.cache_creation_input_tokens, 0);
        let duplicate = event(
            json!({"usageMetadata":{"promptTokenCount":700,"candidatesTokenCount":800}}),
            &capture,
        );
        assert_eq!(duplicate["usageMetadata"]["promptTokenCount"], 10);
        assert_eq!(duplicate["usageMetadata"]["candidatesTokenCount"], 3);
        let capture = capture.lock();
        assert_eq!(capture.shaped, Some(first.shaped));
        assert_eq!(capture.reported, Some(first.reported));
        assert_eq!(capture.upstream_usage.snapshot().unwrap().input_tokens, 700);
    }

    #[test]
    fn gemini_attempt_lifecycle_does_not_cross_capture_boundary() {
        let first = capture();
        event(
            json!({"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":2}}),
            &first,
        );
        assert!(first.lock().stream_usage.committed.is_some());
        let second = capture();
        event(
            json!({"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":1}}),
            &second,
        );
        assert!(!second.lock().stream_usage.seen_terminal);
        assert!(second.lock().stream_usage.committed.is_none());
        assert!(second.lock().reported.is_none());
        assert_eq!(first.lock().reported.unwrap().input_tokens, 9);
    }

    #[test]
    fn gemini_multidata_uses_joined_model_usage_and_output_once() {
        let capture = capture();
        let raw=Bytes::from_static(b"data: {\r\ndata: \"modelVersion\":\"upstream-model\",\r\ndata: \"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello world\"}]},\"finishReason\":\"STOP\"}],\r\ndata: \"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":2}\r\ndata: }\r\n\r\n");
        let parsed = crate::dispatch::sse::parse(raw);
        let semantics = crate::dispatch::stream::inspect_parsed(&parsed, adapter(Platform::Gemini));
        assert!(semantics.has_first_output && semantics.is_terminal);
        let expected = adapter(Platform::Gemini)
            .stream_semantics()
            .estimate_output_tokens(parsed.joined_value().unwrap());
        let plan = ExternalStreamProcessingPlan::from_mode_for_platform(
            StreamResponseMode::EventPassthrough,
            Platform::Gemini,
        );
        let mut batch = process_parsed_sse_event_with_plan_and_transcript(
            parsed,
            None,
            Some(&capture),
            None,
            plan,
            None,
            Some("client-model"),
        );
        crate::dispatch::sse::ensure_joined(&mut batch.events[0]);
        let result = batch.events[0].joined_value().unwrap();
        assert_eq!(result["modelVersion"], "client-model");
        assert_eq!(result["usageMetadata"]["promptTokenCount"], 7);
        assert_eq!(
            capture.lock().upstream_response_model.as_deref(),
            Some("upstream-model")
        );
        assert_eq!(capture.lock().estimated_output_tokens, expected);
        assert!(capture.lock().stream_usage.committed.is_some());
        assert_eq!(batch.events[0].data_values().count(), 1);
    }
}

#[cfg(test)]
mod event_buffer_limit_tests {
    use super::*;
    use crate::platform::{Platform, adapter};

    #[test]
    fn gemini_responses_may_carry_inline_images_and_claude_keeps_its_limits() {
        assert_eq!(
            max_sse_event_buffer_bytes(adapter(Platform::Claude)),
            ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES
        );
        assert_eq!(
            adapter(Platform::Claude).non_stream_response_max_bytes(),
            None
        );
        assert_eq!(
            max_sse_event_buffer_bytes(adapter(Platform::Gemini)),
            32 * 1024 * 1024
        );
        assert_eq!(
            adapter(Platform::Gemini).non_stream_response_max_bytes(),
            Some(32 * 1024 * 1024)
        );
    }
}

#[cfg(test)]
mod stream_error_termination_tests {
    use super::*;
    use crate::platform::{Platform, adapter};
    use serde_json::json;

    fn capture() -> Arc<SyncMutex<ExternalUsageCapture>> {
        Arc::new(SyncMutex::new(ExternalUsageCapture {
            platform: Platform::Gemini,
            ..Default::default()
        }))
    }

    fn drain(
        buffer: &mut Vec<u8>,
        capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    ) -> crate::dispatch::stream::StreamBatch {
        drain_sse_batch_for_downstream(
            None,
            buffer,
            None,
            Some(capture),
            Some(&ExternalStreamErrorMask {
                request_id: "p1-request".into(),
                error_id: "p1-error".into(),
                pool_id: 1,
                pool_name: "p1-pool".into(),
            }),
            ExternalStreamProcessingPlan::from_mode_for_platform(
                StreamResponseMode::EventPassthrough,
                Platform::Gemini,
            ),
            None,
            Some("client-model"),
        )
    }

    #[test]
    fn gemini_error_truncates_batch_before_model_usage_and_output_capture() {
        let capture = capture();
        let mut buffer = b"data: {\"error\":{\"code\":403,\"message\":\"private\"}}\n\ndata: {\"modelVersion\":\"private-model\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"secret tail\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":999,\"candidatesTokenCount\":888}}\n\n".to_vec();
        let batch = drain(&mut buffer, &capture);
        assert_eq!(batch.events.len(), 1);
        assert!(buffer.is_empty());
        assert!(stream_batch_ends_after_error(
            adapter(Platform::Gemini),
            &batch
        ));
        let expected = json!({"error":{"code":503,"message":"The model service did not respond in time. Please try again. (error id: p1-request)","status":"UNAVAILABLE"}});
        assert_eq!(batch.events[0].joined_value(), Some(&expected));
        let capture = capture.lock();
        assert!(capture.stream_error_message.is_some());
        assert!(!capture.stream_usage.seen_terminal);
        assert!(capture.stream_usage.committed.is_none());
        assert!(capture.upstream_usage.snapshot().is_none());
        assert!(capture.upstream_response_model.is_none());
        assert_eq!(capture.estimated_output_tokens, 0);
        assert!(!stream_eof_requires_error(
            adapter(Platform::Gemini),
            &capture
        ));
    }

    #[test]
    fn gemini_terminal_keeps_following_usage_and_commits_it_before_eof() {
        let capture = capture();
        let mut buffer = b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\ndata: {\"usageMetadata\":{\"promptTokenCount\":20,\"cachedContentTokenCount\":4,\"candidatesTokenCount\":3}}\n\n".to_vec();
        let batch = drain(&mut buffer, &capture);
        assert_eq!(batch.events.len(), 2);
        assert!(!stream_batch_ends_after_error(
            adapter(Platform::Gemini),
            &batch
        ));
        let capture = capture.lock();
        assert!(capture.stream_usage.seen_terminal);
        let committed = capture.stream_usage.committed.unwrap();
        assert_eq!(committed.reported.input_tokens, 16);
        assert_eq!(committed.reported.cache_read_input_tokens, 4);
        assert_eq!(committed.reported.cache_creation_input_tokens, 0);
        assert_eq!(committed.reported.output_tokens, 3);
        assert!(!stream_eof_requires_error(
            adapter(Platform::Gemini),
            &capture
        ));
    }

    #[test]
    fn gemini_eof_requires_real_terminal_but_not_usage_and_claude_defaults_stay_off() {
        let capture = capture();
        let mut buffer = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}]}}]}\n\ndata: [DONE]\n\n".to_vec();
        drain(&mut buffer, &capture);
        assert!(stream_eof_requires_error(
            adapter(Platform::Gemini),
            &capture.lock()
        ));
        let mut terminal = b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n".to_vec();
        drain(&mut terminal, &capture);
        assert!(capture.lock().stream_usage.committed.is_none());
        assert!(!stream_eof_requires_error(
            adapter(Platform::Gemini),
            &capture.lock()
        ));
        let claude = adapter(Platform::Claude);
        assert!(!claude.stream_semantics().stop_after_error_event());
        assert!(!claude.stream_semantics().requires_terminal_before_eof());
        assert!(!stream_eof_requires_error(
            claude,
            &ExternalUsageCapture::default()
        ));
    }

    #[test]
    fn malformed_claude_json_becomes_a_masked_terminal_event_and_drops_the_tail() {
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
            platform: Platform::Claude,
            ..Default::default()
        }));
        let mask = ExternalStreamErrorMask {
            request_id: "p1-request".into(),
            error_id: "p1-error".into(),
            pool_id: 1,
            pool_name: "p1-pool".into(),
        };
        let plan = ExternalStreamProcessingPlan::from_mode_for_platform(
            StreamResponseMode::EventPassthrough,
            Platform::Claude,
        );
        let mut buffer = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"mock\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"prefix\"}}\n\nevent: content_block_delta\ndata: {broken\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_vec();
        let batch = drain_sse_batch_for_downstream(
            None,
            &mut buffer,
            None,
            Some(&capture),
            Some(&mask),
            plan,
            None,
            Some("client-model"),
        );

        assert!(buffer.is_empty());
        assert!(batch.terminate_after_error);
        assert!(stream_batch_ends_after_error(
            adapter(Platform::Claude),
            &batch
        ));
        assert_eq!(batch.events.len(), 3);
        let wire = String::from_utf8(batch.bytes).unwrap();
        assert!(!wire.contains("{broken"));
        assert!(!wire.contains("message_stop"));
        let error = batch.events.last().unwrap().joined_value().unwrap();
        assert_eq!(error["type"], "error");
        assert_eq!(error["error"]["type"], "api_error");
        let capture = capture.lock();
        assert_eq!(
            capture.stream_error_message.as_deref(),
            Some("external upstream emitted malformed JSON stream data")
        );
        assert_eq!(
            capture.raw_upstream_error.as_ref().unwrap().status_code,
            Some(StatusCode::OK.as_u16())
        );
    }

    #[test]
    fn malformed_json_detection_preserves_valid_sentinels_and_joined_fragments() {
        let claude = adapter(Platform::Claude);
        let done = crate::dispatch::sse::parse(Bytes::from_static(b"data: [DONE]\n\n"));
        assert!(!event_has_malformed_json_data(&done, claude));
        let claude_fragments = crate::dispatch::sse::parse(Bytes::from_static(
            b"event: message_start\ndata: {\"type\":\"message_start\",\ndata:\t\"message\":{\"model\":\"x\"}}\n\n",
        ));
        assert!(claude_fragments.joined_value().is_some());
        assert!(!event_has_malformed_json_data(&claude_fragments, claude));

        let gemini = adapter(Platform::Gemini);
        let fragments =
            crate::dispatch::sse::parse(Bytes::from_static(b"data: {\"n\":\ndata: 1}\n\n"));
        assert!(fragments.joined_value().is_some());
        assert!(!event_has_malformed_json_data(&fragments, gemini));
        let invalid = crate::dispatch::sse::parse(Bytes::from_static(b"data: {broken}\n\n"));
        assert!(event_has_malformed_json_data(&invalid, gemini));
    }
}
