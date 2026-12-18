//! 调度职责：record。

use super::*;

pub(super) struct ExternalStreamUsageRecordContext {
    pub(super) config: AccountsConfig,
    pub(super) route: DispatchRequest,
    pub(super) pool: Account,
    pub(super) attempts: Vec<AccountAttempt>,
    pub(super) outbound_model: Option<String>,
    pub(super) outbound_body: Bytes,
    pub(super) usage_capture: Option<Arc<SyncMutex<ExternalUsageCapture>>>,
    pub(super) usage_projection: Option<ExternalUsageProjectionContext>,
}

pub(super) fn external_standard_usage_for_status(
    status: UsageRecordStatus,
    request_input_tokens: i32,
    usage: Option<AccountUsageSnapshot>,
) -> AccountUsageSnapshot {
    if status == UsageRecordStatus::Success {
        return usage.unwrap_or(AccountUsageSnapshot {
            total_input_tokens: request_input_tokens.max(0),
            input_tokens: request_input_tokens.max(0),
            billable_input_tokens: request_input_tokens.max(0),
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        });
    }

    AccountUsageSnapshot {
        total_input_tokens: request_input_tokens.max(0),
        input_tokens: 0,
        billable_input_tokens: 0,
        output_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

pub(super) fn external_record_usage_source(
    billing: Option<&AccountBilling>,
    usage_present: bool,
) -> UsageSource {
    if billing.is_some_and(|billing| billing.usage_estimated) {
        UsageSource::RequestEstimate
    } else if billing.is_some_and(|billing| billing.usage_projection_applied) {
        UsageSource::LocalPromptCache
    } else if usage_present {
        UsageSource::UpstreamMetadata
    } else {
        UsageSource::RequestEstimate
    }
}

struct ExternalStreamUsageGuard {
    pub(super) manager: DispatchManager,
    pub(super) config: AccountsConfig,
    pub(super) route: DispatchRequest,
    pub(super) pool: Account,
    pub(super) attempts: Vec<AccountAttempt>,
    pub(super) outbound_model: Option<String>,
    pub(super) outbound_body: Bytes,
    pub(super) usage_capture: Option<Arc<SyncMutex<ExternalUsageCapture>>>,
    pub(super) usage_projection: Option<ExternalUsageProjectionContext>,
    pub(super) response_status: StatusCode,
    pub(super) response_content_type: Option<String>,
    pub(super) chunks_before_first_output: u32,
    pub(super) events_before_first_output: u32,
    downstream_chunks_forwarded: u64,
    downstream_bytes_forwarded: u64,
    pub(super) estimated_output_tokens: i32,
    /// 已经把终止事件（`message_stop`、带 `stop_reason` 的 `message_delta`、`[DONE]`）
    /// 转发给下游。此后下游关连接是“读完即走”，不是中途断开。
    terminal_event_forwarded: bool,
    pub(super) completed: bool,
}

fn record_external_stream_end(
    route: &DispatchRequest,
    pool: &Account,
    attempts: &[AccountAttempt],
    reason: &str,
    detail: Option<&str>,
    chunks_forwarded: u64,
    bytes_forwarded: u64,
) {
    if !crate::diagnostics::capture::is_active() {
        return;
    }
    let downstream_committed = route.ctx.budget.snapshot().downstream_committed;
    crate::diagnostics::capture::record("upstream_stream_end", Some(&route.ctx.request_id), || {
        json!({
            "poolId": pool.id,
            "reason": reason,
            "detail": detail,
            "attempt": attempts.len(),
            "chunksForwarded": chunks_forwarded,
            "bytesForwarded": bytes_forwarded,
            "downstreamCommitted": downstream_committed,
        })
    });
}

impl ExternalStreamUsageGuard {
    pub(super) fn upstream_response_model(&self) -> Option<String> {
        self.usage_capture
            .as_ref()
            .and_then(|capture| capture.lock().upstream_response_model.clone())
    }

    fn take_downstream_chunk_facts(
        &mut self,
        chunk: &Bytes,
    ) -> crate::dispatch::chunk_facts::DownstreamChunkFacts {
        if let Some(capture) = self.usage_capture.as_ref() {
            return capture.lock().downstream_chunks.take(chunk.len());
        }
        let adapter = self.route.ctx.adapter;
        let mut facts = crate::dispatch::chunk_facts::DownstreamChunkFacts {
            byte_len: chunk.len() as u64,
            ..Default::default()
        };
        let mut offset = 0;
        while let Some((index, delimiter_len)) = find_sse_event_delimiter(&chunk[offset..]) {
            let end = offset + index + delimiter_len;
            let mut parsed = crate::dispatch::sse::parse(chunk.slice(offset..end));
            crate::dispatch::stream::prepare_joined(&mut parsed, adapter);
            let semantics = crate::dispatch::stream::inspect_parsed(&parsed, adapter);
            if facts.first_output_event.is_none() && semantics.has_first_output {
                facts.first_output_event = Some(facts.complete_events);
            }
            facts.complete_events = facts.complete_events.saturating_add(1);
            facts.has_terminal_event |= semantics.is_terminal;
            facts.estimated_output_tokens = facts
                .estimated_output_tokens
                .saturating_add(semantics.estimated_output_tokens);
            offset = end;
        }
        facts
    }

    fn record_downstream_chunk(
        &mut self,
        chunk: &Bytes,
        facts: crate::dispatch::chunk_facts::DownstreamChunkFacts,
    ) {
        debug_assert_eq!(facts.byte_len, chunk.len() as u64);
        self.downstream_chunks_forwarded = self.downstream_chunks_forwarded.saturating_add(1);
        self.downstream_bytes_forwarded = self
            .downstream_bytes_forwarded
            .saturating_add(chunk.len() as u64);
        self.terminal_event_forwarded |= facts.has_terminal_event;
    }

    fn mark_first_token_if_output(
        &mut self,
        chunk: &Bytes,
        facts: crate::dispatch::chunk_facts::DownstreamChunkFacts,
    ) {
        debug_assert_eq!(facts.byte_len, chunk.len() as u64);
        self.estimated_output_tokens = self
            .estimated_output_tokens
            .saturating_add(facts.estimated_output_tokens);
        if self.route.first_token_latency_ms.load(Ordering::Relaxed) > 0 {
            return;
        }
        let Some(first_output_event) = facts.first_output_event else {
            self.chunks_before_first_output = self.chunks_before_first_output.saturating_add(1);
            self.events_before_first_output = self
                .events_before_first_output
                .saturating_add(facts.complete_events);
            return;
        };
        let elapsed = self.route.ctx.started_at().elapsed().as_millis().max(1) as u64;
        if self
            .route
            .first_token_latency_ms
            .compare_exchange(0, elapsed, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let events_before = self
                .events_before_first_output
                .saturating_add(first_output_event);
            self.route.latency_trace.mark_first_output(
                elapsed,
                self.chunks_before_first_output,
                events_before,
            );
        }
    }

    pub(super) fn record_success(&mut self) {
        if self.completed {
            return;
        }
        let stream_error_message = self
            .usage_capture
            .as_ref()
            .and_then(|capture| capture.lock().stream_error_message.clone());
        if let Some(message) = stream_error_message {
            record_external_stream_end(
                &self.route,
                &self.pool,
                &self.attempts,
                "upstream_status_error",
                Some(&message),
                self.downstream_chunks_forwarded,
                self.downstream_bytes_forwarded,
            );
            // SSE error events arrive with an HTTP 2xx response and therefore
            // bypass the outer request error path. They are still genuine
            // upstream failures and must feed passive pool quality.
            self.manager
                .record_pool_quality_sample(&self.config, self.pool.id, false, None, None);
            account_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
                config: &self.config,
                route: &self.route,
                pool: &self.pool,
                outbound_model: self.outbound_model.as_deref(),
                status: UsageRecordStatus::StreamError,
                response_status: self.response_status,
                response_content_type: self.response_content_type.as_deref(),
                outbound_body: &self.outbound_body,
                capture: self.usage_capture.as_ref(),
                billing: None,
                estimated_output_tokens: self.estimated_output_tokens,
                terminal_message: Some(&message),
            });
            account_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
                config: &self.config,
                route: &self.route,
                pool: &self.pool,
                outbound_model: self.outbound_model.as_deref(),
                status: UsageRecordStatus::StreamError,
                response_status: self.response_status,
                response_content_type: self.response_content_type.as_deref(),
                outbound_body: &self.outbound_body,
                capture: self.usage_capture.as_ref(),
                billing: None,
                estimated_output_tokens: self.estimated_output_tokens,
                terminal_message: Some(&message),
            });
            self.manager.record_external(
                &self.route,
                Some(&self.pool),
                self.attempts.clone(),
                UsageRecordStatus::StreamError,
                Some("stream_error".to_string()),
                Some(message.clone()),
                Some(format!("stream_error: {}", message)),
                UsageErrorDiagnostics {
                    status_code: Some(StatusCode::OK.as_u16()),
                    source: Some("external_account_stream".to_string()),
                    error_id: Some(self.route.ctx.error_id.clone()),
                    metadata: Some(json!({ "streamErrorEvent": true })),
                    public_error: Some(errors::external_stream_public_error_with_adapter(
                        self.route.ctx.adapter,
                        &self.route.ctx.request_id,
                        "api_error",
                        &self.route.ctx.error_id,
                    )),
                    raw_upstream_error: self
                        .usage_capture
                        .as_ref()
                        .and_then(|capture| capture.lock().raw_upstream_error.clone()),
                },
                None,
                None,
                self.upstream_response_model(),
            );
            self.completed = true;
            return;
        }
        let downstream_stop_reason = self
            .usage_capture
            .as_ref()
            .and_then(|capture| capture.lock().downstream_stop_reason.clone());
        let billing = self
            .usage_capture
            .as_ref()
            .and_then(|capture| account_billing_from_capture_ref(&self.route, &self.pool, capture))
            .or_else(|| {
                self.usage_capture.as_ref().and_then(|capture| {
                    account_billing_from_stream_estimate(
                        &self.route,
                        &self.pool,
                        capture,
                        self.usage_projection.as_ref(),
                        self.estimated_output_tokens,
                    )
                })
            });
        if let Some(projection) = self.usage_projection.as_ref() {
            projection.record_success();
        }
        account_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::Success,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: billing.as_ref(),
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: None,
        });
        account_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::Success,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: billing.as_ref(),
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: None,
        });
        record_external_stream_end(
            &self.route,
            &self.pool,
            &self.attempts,
            "completed",
            None,
            self.downstream_chunks_forwarded,
            self.downstream_bytes_forwarded,
        );
        self.manager.record_external_success(
            &self.config,
            &self.route,
            &self.pool,
            self.attempts.clone(),
            billing,
            downstream_stop_reason,
        );
        self.completed = true;
    }

    fn record_stream_error(&mut self, message: &str) {
        if self.completed {
            return;
        }
        record_external_stream_end(
            &self.route,
            &self.pool,
            &self.attempts,
            "internal_error",
            Some(message),
            self.downstream_chunks_forwarded,
            self.downstream_bytes_forwarded,
        );
        // A body/read failure happens after response headers were returned, so
        // the outer dispatch loop cannot record it. Count it here instead.
        self.manager
            .record_pool_quality_sample(&self.config, self.pool.id, false, None, None);
        account_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::StreamError,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        account_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::StreamError,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        self.manager.record_external(
            &self.route,
            Some(&self.pool),
            self.attempts.clone(),
            UsageRecordStatus::StreamError,
            Some("stream_error".to_string()),
            Some(message.to_string()),
            Some(format!("stream_error: {}", message)),
            UsageErrorDiagnostics {
                status_code: None,
                source: Some("external_stream".to_string()),
                error_id: Some(self.route.ctx.error_id.clone()),
                metadata: Some(json!({ "streamTransportError": true })),
                public_error: Some(errors::external_stream_public_error_with_adapter(
                    self.route.ctx.adapter,
                    &self.route.ctx.request_id,
                    "api_error",
                    &self.route.ctx.error_id,
                )),
                raw_upstream_error: None,
            },
            None,
            None,
            self.upstream_response_model(),
        );
        self.completed = true;
    }

    fn record_client_dropped(&mut self) {
        if self.completed {
            return;
        }
        let message = "external stream body dropped before completion";
        record_external_stream_end(
            &self.route,
            &self.pool,
            &self.attempts,
            "client_dropped",
            Some(message),
            self.downstream_chunks_forwarded,
            self.downstream_bytes_forwarded,
        );
        account_usage_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::ClientDropped,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        account_wire_debug_stream_record(ExternalUsageDebugStreamRecordContext {
            config: &self.config,
            route: &self.route,
            pool: &self.pool,
            outbound_model: self.outbound_model.as_deref(),
            status: UsageRecordStatus::ClientDropped,
            response_status: self.response_status,
            response_content_type: self.response_content_type.as_deref(),
            outbound_body: &self.outbound_body,
            capture: self.usage_capture.as_ref(),
            billing: None,
            estimated_output_tokens: self.estimated_output_tokens,
            terminal_message: Some(message),
        });
        self.manager.record_external(
            &self.route,
            Some(&self.pool),
            self.attempts.clone(),
            UsageRecordStatus::ClientDropped,
            Some("client_dropped".to_string()),
            Some(message.to_string()),
            Some(format!("client_dropped: {}", message)),
            UsageErrorDiagnostics {
                status_code: None,
                source: Some("downstream_client".to_string()),
                error_id: Some(self.route.ctx.error_id.clone()),
                metadata: None,
                public_error: None,
                raw_upstream_error: None,
            },
            None,
            None,
            self.upstream_response_model(),
        );
        self.completed = true;
    }
}

impl Drop for ExternalStreamUsageGuard {
    fn drop(&mut self) {
        // 下游已经收到终止事件后才关连接（例如读到 message_stop 就 Close 的客户端），
        // 这次响应是完整的：按成功落账并保留 usage，只是比上游 EOF 早了一步。
        if !self.completed && self.terminal_event_forwarded {
            self.record_success();
            return;
        }
        self.record_client_dropped();
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct EstimatedExternalUsage {
    pub(super) request_input_tokens: i32,
    pub(super) raw: CacheUsage,
    pub(super) shaped: CacheUsage,
    pub(super) reported: CacheUsage,
    pub(super) projected: bool,
}

pub(super) fn account_billing_from_capture(
    route: &DispatchRequest,
    pool: &Account,
    capture: ExternalUsageCapture,
) -> Option<AccountBilling> {
    // Keep the legacy decision to estimate missing usage before choosing raw statistics.
    let legacy_raw = capture.raw?;
    let (raw, raw_cost_usage) = pool
        .raw_usage_source
        .select(legacy_raw, capture.upstream_usage.snapshot());
    let reported = capture.reported.or(capture.raw).unwrap_or(raw);
    let shaped = capture
        .shaped
        .or(capture.reported)
        .or(capture.raw)
        .unwrap_or(raw);
    let stream_response_mode = capture
        .stream_response_mode
        .map(|mode| mode.as_str().to_string());
    let mut billing = account_billing(
        route,
        pool,
        capture.request_input_tokens,
        (raw, raw_cost_usage),
        shaped,
        reported,
        capture.projected,
    );
    billing.stream_response_mode = stream_response_mode;
    billing.usage_estimated = capture.usage_estimated;
    billing.usage_estimate_reason = capture.usage_estimate_reason;
    billing.usage_candidate_path = capture.usage_candidate_path;
    billing.body_usage_projection_applied =
        capture.body_usage_projection_applied || capture.projected;
    billing.upstream_response_model = capture.upstream_response_model;
    billing.raw_upstream_usage = capture.raw_upstream_usage;
    Some(billing)
}

pub(super) fn account_billing_from_capture_ref(
    route: &DispatchRequest,
    pool: &Account,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
) -> Option<AccountBilling> {
    account_billing_from_capture(route, pool, capture.lock().clone())
}

pub(super) fn account_billing_from_stream_estimate(
    route: &DispatchRequest,
    pool: &Account,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    projection: Option<&ExternalUsageProjectionContext>,
    estimated_output_tokens: i32,
) -> Option<AccountBilling> {
    let capture = capture.lock().clone();
    let request_input_tokens = capture
        .request_input_tokens
        .unwrap_or_else(|| estimated_external_request_input_tokens(route, projection));
    if request_input_tokens <= 0 && estimated_output_tokens <= 0 {
        return None;
    }

    let estimated = estimated_external_usage_from_parts_with_adapter(
        route.ctx.adapter,
        request_input_tokens,
        estimated_output_tokens,
        projection,
        true,
    );
    let (raw, raw_cost_usage) = pool
        .raw_usage_source
        .select(estimated.raw, capture.upstream_usage.snapshot());
    let mut billing = account_billing(
        route,
        pool,
        Some(estimated.request_input_tokens),
        (raw, raw_cost_usage),
        estimated.shaped,
        estimated.reported,
        estimated.projected,
    );
    billing.stream_response_mode = capture
        .stream_response_mode
        .map(|mode| mode.as_str().to_string());
    billing.usage_estimated = true;
    billing.usage_estimate_reason = Some("missing_stream_usage".to_string());
    billing.usage_candidate_path = Some("$stream.estimated".to_string());
    billing.body_usage_projection_applied = estimated.projected;
    billing.upstream_response_model = capture.upstream_response_model;
    billing.raw_upstream_usage = capture.raw_upstream_usage;
    Some(billing)
}

impl DispatchManager {
    pub(super) fn record_external_success(
        &self,
        config: &AccountsConfig,
        route: &DispatchRequest,
        pool: &Account,
        attempts: Vec<AccountAttempt>,
        billing: Option<AccountBilling>,
        downstream_stop_reason: Option<String>,
    ) {
        self.reset_pool_auto_disable_failure_counts(pool.id);
        // 成功回灌：此前账号只有失败信号靠 TTL 过期，成功请求对调度零反馈，
        // 导致质量曲线只降不升。这里补上延迟 EWMA 与失败率衰减。
        let ttft_ms = match route.first_token_latency_ms.load(Ordering::Acquire) {
            0 => None,
            value => Some(value),
        };
        let latency_ms = route
            .ctx
            .started_at()
            .elapsed()
            .as_millis()
            .min(u64::MAX as u128) as u64;
        self.record_pool_quality_sample(config, pool.id, true, ttft_ms, Some(latency_ms));
        self.record_external(
            route,
            Some(pool),
            attempts,
            UsageRecordStatus::Success,
            None,
            None,
            None,
            UsageErrorDiagnostics::default(),
            billing,
            downstream_stop_reason,
            None,
        );
    }

    pub(super) fn record_external_client_dropped(
        &self,
        route: &DispatchRequest,
        pool: Option<&Account>,
        attempts: Vec<AccountAttempt>,
    ) {
        self.record_external(
            route,
            pool,
            attempts,
            UsageRecordStatus::ClientDropped,
            Some("client_dropped".to_string()),
            Some(EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE.to_string()),
            Some(format!(
                "client_dropped: {}",
                EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE
            )),
            UsageErrorDiagnostics {
                status_code: None,
                source: Some("downstream_client".to_string()),
                error_id: Some(route.ctx.error_id.clone()),
                metadata: None,
                public_error: None,
                raw_upstream_error: None,
            },
            None,
            None,
            None,
        );
    }

    pub(super) fn record_external_failure(
        &self,
        route: &DispatchRequest,
        pool: Option<&Account>,
        attempts: Vec<AccountAttempt>,
        error_type: &str,
        error_message: &str,
        mut diagnostics: UsageErrorDiagnostics,
    ) {
        let error_detail = format!("{}: {}", error_type, error_message);
        if diagnostics.public_error.is_none() {
            let status = diagnostics
                .status_code
                .and_then(|status| StatusCode::from_u16(status).ok())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            diagnostics.public_error = Some(errors::external_public_error_from_parts_with_adapter(
                route.ctx.adapter,
                &route.ctx.request_id,
                status,
                error_type,
                false,
                error_message,
                &route.ctx.error_id,
            ));
        }
        self.record_external(
            route,
            pool,
            attempts,
            UsageRecordStatus::Error,
            Some(error_type.to_string()),
            Some(error_message.to_string()),
            Some(error_detail),
            diagnostics,
            None,
            None,
            None,
        );
    }

    pub(super) fn wrap_external_stream_usage_record(
        &self,
        response: Response,
        ctx: ExternalStreamUsageRecordContext,
    ) -> Response {
        let ExternalStreamUsageRecordContext {
            config,
            route,
            pool,
            attempts,
            outbound_model,
            outbound_body,
            usage_capture,
            usage_projection,
        } = ctx;
        let capture_request_id = route.ctx.request_id.clone();
        let (parts, body) = response.into_parts();
        let response_status = parts.status;
        let response_content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let data_stream = body.into_data_stream();
        let guard = ExternalStreamUsageGuard {
            manager: self.clone(),
            config,
            route,
            pool,
            attempts,
            outbound_model,
            outbound_body,
            usage_capture,
            usage_projection,
            response_status,
            response_content_type,
            chunks_before_first_output: 0,
            events_before_first_output: 0,
            downstream_chunks_forwarded: 0,
            downstream_bytes_forwarded: 0,
            estimated_output_tokens: 0,
            terminal_event_forwarded: false,
            completed: false,
        };
        let stream = futures::stream::unfold(
            (data_stream, Some(guard)),
            |(mut data_stream, mut guard)| async move {
                match data_stream.next().await {
                    Some(Ok(chunk)) => {
                        if let Some(guard_ref) = guard.as_mut() {
                            let facts = guard_ref.take_downstream_chunk_facts(&chunk);
                            guard_ref.record_downstream_chunk(&chunk, facts);
                            if !chunk.is_empty() {
                                guard_ref.route.ctx.budget.mark_downstream_committed();
                            }
                            guard_ref.mark_first_token_if_output(&chunk, facts);
                        }
                        Some((Ok(chunk), (data_stream, guard)))
                    }
                    Some(Err(_)) => {
                        if let Some(mut guard) = guard.take() {
                            tracing::warn!(
                                request_id = %guard.route.ctx.request_id,
                                error_id = %guard.route.ctx.error_id,
                                pool_id = guard.pool.id,
                                pool_name = %guard.pool.name,
                                error_class = "external_stream_response_error",
                                "external stream response failed"
                            );
                            guard.record_stream_error("external stream response failed");
                        }
                        Some((
                            Err(std::io::Error::new(
                                std::io::ErrorKind::Other,
                                "external stream response failed".to_string(),
                            )),
                            (data_stream, None),
                        ))
                    }
                    None => {
                        if let Some(mut guard) = guard.take() {
                            guard.record_success();
                        }
                        None
                    }
                }
            },
        );
        if crate::diagnostics::capture::is_active() {
            let stream = crate::diagnostics::capture::tap_client_stream(
                capture_request_id,
                "external",
                stream,
            );
            return Response::from_parts(parts, Body::from_stream(stream));
        }
        Response::from_parts(parts, Body::from_stream(stream))
    }

    pub(super) fn record_external(
        &self,
        route: &DispatchRequest,
        pool: Option<&Account>,
        attempts: Vec<AccountAttempt>,
        status: UsageRecordStatus,
        error_type: Option<String>,
        error_message: Option<String>,
        error_detail: Option<String>,
        error_diagnostics: UsageErrorDiagnostics,
        billing: Option<AccountBilling>,
        downstream_stop_reason: Option<String>,
        upstream_response_model: Option<String>,
    ) {
        // 失败或断开的流没有计费明细，上游模型由调用方从采集状态直接给出。
        let upstream_response_model = upstream_response_model.or_else(|| {
            billing
                .as_ref()
                .and_then(|billing| billing.upstream_response_model.clone())
        });
        let request_input_tokens = if route.request_input_tokens > 0 {
            route.request_input_tokens
        } else {
            billing
                .as_ref()
                .and_then(|billing| billing.request_input_tokens)
                .filter(|tokens| *tokens > 0)
                .unwrap_or_else(|| estimated_external_request_input_tokens(route, None))
        };
        let usage = billing
            .as_ref()
            .filter(|_| status == UsageRecordStatus::Success)
            .map(|billing| billing.reported_usage);
        let input_tokens = request_input_tokens;
        let standard_usage =
            external_standard_usage_for_status(status, request_input_tokens, usage);
        let compat_input_tokens = standard_usage.input_tokens;
        let billable_input_tokens = standard_usage.billable_input_tokens;
        let output_tokens = standard_usage.output_tokens;
        let cache_read_input_tokens = standard_usage.cache_read_input_tokens;
        let cache_creation_input_tokens = standard_usage.cache_creation_input_tokens;
        let cache_creation_5m_input_tokens = standard_usage.cache_creation_5m_input_tokens;
        let cache_creation_1h_input_tokens = standard_usage.cache_creation_1h_input_tokens;
        let pricing_available = billing
            .as_ref()
            .filter(|_| status == UsageRecordStatus::Success)
            .is_some_and(|billing| billing.pricing_available);
        let estimated_cost_usd = billing
            .as_ref()
            .filter(|_| status == UsageRecordStatus::Success)
            .filter(|billing| billing.pricing_available)
            .map(|billing| billing.billable_cost_usd)
            .unwrap_or(0.0);
        let pricing_model = billing
            .as_ref()
            .filter(|_| status == UsageRecordStatus::Success)
            .and_then(|billing| billing.pricing_model.clone());
        let usage_source = external_record_usage_source(billing.as_ref(), usage.is_some());
        let duration_ms = route.ctx.started_at().elapsed().as_millis() as u64;
        let external_outbound_model = attempts
            .iter()
            .rev()
            .find_map(|attempt| attempt.outbound_model.clone());
        let latency_trace = external_usage_latency_trace(route);
        route.services.recorder.record(UsageRecord {
            route_id: route
                .ctx
                .compiled_routes
                .routes
                .get(route.ctx.route_index)
                .map(|route| route.config.id),
            config_generation: route.ctx.compiled_routes.generation,
            platform: route.ctx.facts.platform,
            account_cost_usd: if status == UsageRecordStatus::Success {
                billing
                    .as_ref()
                    .map(|billing| {
                        billing.raw_cost_usd * pool.map(|p| p.cost_multiplier).unwrap_or(1.0)
                    })
                    .unwrap_or(0.0)
            } else {
                0.0
            },
            id: route.ctx.request_id.clone(),
            created_at: Utc::now().to_rfc3339(),
            endpoint: route.ctx.endpoint.to_string(),
            stream: route.is_stream(),
            model: route.requested_model(),
            requested_max_tokens: route.requested_max_tokens(),
            downstream_stop_reason,
            upstream_model: route.resolution.upstream_model.clone(),
            external_outbound_model,
            upstream_response_model,
            model_resolution_source: route.resolution.source.clone(),
            model_resolution_note: route.resolution.note.clone(),
            conversation_id: route.stable_conversation_id(),
            request_api_key_id: route.ctx.request_api_key_id.clone(),
            credential_id: None,
            credential_label: None,
            status,
            usage_source,
            raw_upstream_usage: billing
                .as_ref()
                .and_then(|billing| billing.raw_upstream_usage.clone()),
            raw_usage: billing
                .as_ref()
                .filter(|_| status == UsageRecordStatus::Success)
                .map(|billing| billing.raw_usage),
            total_input_tokens: input_tokens,
            compat_input_tokens,
            billable_input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
            estimated_cost_usd,
            // External-pool raw cost is either priced from the upstream usage
            // or, when upstream omitted usage, from the explicit local
            // estimate captured in the billing object. Do not replace an
            // unavailable raw price with the shaped/billable estimate: that
            // would make the generic "original cost" field silently change
            // meaning.
            original_cost_usd: if status == UsageRecordStatus::Success {
                billing
                    .as_ref()
                    .map(|billing| billing.raw_cost_usd)
                    .unwrap_or(estimated_cost_usd)
            } else {
                0.0
            },

            pricing_available,
            pricing_model,
            duration_ms,
            first_token_latency_ms: {
                let value = route.first_token_latency_ms.load(Ordering::Acquire);
                (value > 0).then_some(value)
            },
            response_latency_ms: Some(duration_ms),
            latency_trace: Some(latency_trace),
            simulated: usage_source.is_simulated(),

            route_kind: Some(UsageRouteKind::Account),
            route_subtype: Some(route.route_subtype),

            account_id: pool.map(|pool| pool.id),
            account_name: pool.map(|pool| pool.name.clone()),
            external_attempts: attempts,
            usage_projection_applied: billing
                .as_ref()
                .map(|billing| billing.usage_projection_applied),
            account_billing: billing,
            error_type,
            error_message,
            error_detail,
            error_status_code: error_diagnostics.status_code,
            error_source: error_diagnostics.source,
            error_id: error_diagnostics.error_id,
            error_metadata: error_diagnostics.metadata,
            raw_upstream_error: error_diagnostics.raw_upstream_error,
            public_error_status_code: error_diagnostics
                .public_error
                .as_ref()
                .map(|error| error.status_code),
            public_error_type: error_diagnostics
                .public_error
                .as_ref()
                .map(|error| error.error_type.clone()),
            public_error_message: error_diagnostics.public_error.map(|error| error.message),
            payload_breakdown: route
                .payload_breakdown
                .as_ref()
                .and_then(|breakdown| serde_json::to_value(breakdown).ok()),
            payload_guard_report: route
                .payload_guard_report
                .as_ref()
                .and_then(|report| serde_json::to_value(report).ok()),
        });
    }
}
