//! 调度职责：failover。

use super::*;

/// Extra pre-output failovers allowed after the shared dispatch deadline has passed.
const ACCOUNT_PRE_OUTPUT_FAILOVERS_PAST_DEADLINE: u32 = 2;

pub(super) fn effective_account_pre_output_stream_retry_enabled(
    pool: &Account,
    config: &AccountsConfig,
) -> bool {
    match pool.pre_output_stream_retry_mode {
        StreamRetryMode::Enabled | StreamRetryMode::EarlyCommit => true,
        StreamRetryMode::Disabled => false,
        StreamRetryMode::Inherit => config.stream_pre_output_retry_enabled,
    }
}

/// 只有流式请求、且本次请求所有可选池都设置了“提前提交首包”时才启用。
/// 混合时不启用：普通池的首输出前语义（缓冲、首个输出超时）保持不变。
pub(super) fn route_prefers_early_commit(
    pools: &[Account],
    route: &DispatchRequest,
    config: &AccountsConfig,
) -> bool {
    if !route.ctx.adapter.early_commit_protocol().supported() {
        return false;
    }
    let support_candidates = normalize_account_support_candidates_for_platform(
        route.ctx.facts.platform,
        route.model_candidates_for_support().into_iter().flatten(),
    );
    let eligible = pools
        .iter()
        .filter(|pool| {
            pool.platform == route.ctx.facts.platform
                && pool.enabled
                && !pool.is_auto_disabled_now()
                && route_account_allowed(
                    route.ctx.facts.platform,
                    config,
                    pool.id,
                    Some(&route.ctx.endpoint),
                    Some(&support_candidates),
                )
                && account_route_allowed(pool, Some(&route.ctx.endpoint))
                && account_matches_supported_models_normalized(pool, Some(&support_candidates))
        })
        .collect::<Vec<_>>();
    route.ctx.adapter.early_commit_protocol().supported()
        && !eligible.is_empty()
        && eligible
            .iter()
            .all(|pool| account_stream_early_commit_enabled(pool))
}

fn account_stream_early_commit_enabled(pool: &Account) -> bool {
    pool.pre_output_stream_retry_mode == StreamRetryMode::EarlyCommit
}

pub(super) fn should_retry_external_payload_guard(
    route: &DispatchRequest,
    err: &AccountError,
) -> bool {
    retry_pipeline::should_retry_payload_guard(route, err)
}

pub(super) fn external_payload_guard_retry_route(
    route: &DispatchRequest,
) -> Option<DispatchRequest> {
    retry_pipeline::payload_guard_retry_route(route)
}

fn should_retry_external_cross_pool(config: &AccountsConfig, err: &AccountError) -> bool {
    retry_pipeline::should_retry_cross_pool(config, err)
}

fn external_same_pool_retry_delay(config: &AccountsConfig) -> Option<Duration> {
    retry_pipeline::same_pool_retry_delay(config)
}

fn model_precheck_facts(
    authoritative_pools: &[Account],
    route: &DispatchRequest,
    config: &AccountsConfig,
) -> (usize, bool) {
    let models = normalize_account_support_candidates_for_platform(
        route.ctx.facts.platform,
        route.model_candidates_for_support().into_iter().flatten(),
    );
    let enabled = authoritative_pools
        .iter()
        .filter(|pool| pool.platform == route.ctx.facts.platform && pool.enabled)
        .collect::<Vec<_>>();
    let accepts_model = enabled.iter().any(|pool| {
        route_account_allowed(
            route.ctx.facts.platform,
            config,
            pool.id,
            Some(&route.ctx.endpoint),
            Some(&models),
        ) && account_route_allowed(pool, Some(&route.ctx.endpoint))
            && account_matches_supported_models_normalized(pool, Some(&models))
    });
    (enabled.len(), accepts_model)
}

fn external_model_precheck_final_error(
    classifier: &dyn crate::platform::errors::UpstreamErrorClassifier,
    requested_model: &str,
    error_id: &str,
) -> AccountFinalError {
    AccountFinalError {
        status: StatusCode::NOT_FOUND,
        response_error_type: "not_found_error".into(),
        route_error_type: "model_not_found".into(),
        message: classifier.model_precheck_public_message(requested_model),
        error_id: error_id.to_string(),
        retryable: false,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    }
}

impl DispatchManager {
    /// 记一条 `model_not_found` 失败并给出对外的 404；`reason` 只进记录，不对外。
    fn reject_model_not_found(&self, route: &DispatchRequest, reason: &str) -> AccountFinalError {
        let classifier = route.ctx.adapter.error_classifier();
        let final_error = external_model_precheck_final_error(
            classifier,
            &route.requested_model(),
            &route.ctx.error_id,
        );
        let mut diagnostics =
            synthetic_external_error_diagnostics(route, StatusCode::NOT_FOUND, "external_dispatch");
        if classifier.model_precheck_uses_public_diagnostics() {
            diagnostics.public_error = Some(
                final_error.public_error_for_adapter(route.ctx.adapter, &route.ctx.request_id),
            );
        }
        self.record_external_failure(
            route,
            None,
            Vec::new(),
            "model_not_found",
            reason,
            diagnostics,
        );
        final_error
    }

    pub async fn forward_with_failover(
        &self,
        config: AccountsConfig,
        route: DispatchRequest,
    ) -> Response {
        let request_id = route.ctx.request_id.clone();
        let adapter = route.ctx.adapter;
        match self.forward_with_failover_result(config, route).await {
            AccountForwardOutcome::Response(response) => response,
            AccountForwardOutcome::FinalError(err) => {
                err.into_response_with_adapter(&request_id, adapter)
            }
        }
    }

    pub async fn forward_with_failover_result(
        &self,
        config: AccountsConfig,
        route: DispatchRequest,
    ) -> AccountForwardOutcome {
        // 装箱：换池循环的 future 很大，直接内联会撑大所有调用方的栈帧。
        if route.early_commit.is_some()
            || !route.is_stream()
            || !config.enabled
            || route.resolution.is_unsupported()
        {
            return Box::pin(self.forward_with_failover_inner(config, route, None)).await;
        }
        // 只加载一次权威快照并交给换池循环复用，不因判断模式多等一次。
        let snapshot = self
            .load_authoritative_pool_snapshot_for_platform(route.ctx.facts.platform)
            .await;
        let early_commit = snapshot
            .as_ref()
            .is_ok_and(|pools| route_prefers_early_commit(pools, &route, &config));
        if early_commit {
            return Box::pin(self.forward_with_early_commit(config, route, snapshot)).await;
        }
        Box::pin(self.forward_with_failover_inner(config, route, Some(snapshot))).await
    }

    /// 收到首个上游 message_start 后返回 SSE，之前的失败保持 HTTP 错误语义。
    /// 后台换池循环的后续内容接到同一个 body，下游断开后停止重试。
    pub(super) async fn forward_with_early_commit(
        &self,
        config: AccountsConfig,
        mut route: DispatchRequest,
        snapshot: Result<Arc<Vec<Account>>, AccountSelectionUnavailable>,
    ) -> AccountForwardOutcome {
        let adapter = route.ctx.adapter;
        let request_id = route.ctx.request_id.clone();
        let error_id = route.ctx.error_id.clone();
        let (ready_sender, ready_receiver) = tokio::sync::oneshot::channel();
        let started_at = route.ctx.started_at();
        let latency_trace = route.latency_trace.clone();
        let (downstream, receiver) = early_commit_route::ExternalEarlyCommitDownstream::new(
            route.ctx.adapter.early_commit_protocol(),
            Arc::new(move || latency_trace.mark_downstream_first_byte(started_at)),
            ready_sender,
        );
        route.early_commit = Some(downstream.clone());
        let manager = self.clone();
        let (tail_sender, tail_receiver) = tokio::sync::oneshot::channel::<EarlyCommitTail>();
        let task_downstream = downstream.clone();
        let task_request_id = request_id.clone();
        let task_error_id = error_id.clone();
        let task = tokio::spawn(async move {
            let idle_timeout = (config.stream_idle_timeout_secs > 0)
                .then(|| Duration::from_secs(config.stream_idle_timeout_secs));
            let mut keepalive =
                tokio::time::interval(account_stream_keepalive_interval(idle_timeout));
            keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let forward = manager.forward_with_failover_inner(config, route, Some(snapshot));
            tokio::pin!(forward);
            let outcome = loop {
                tokio::select! {
                    outcome = &mut forward => break outcome,
                    _ = keepalive.tick() => {
                        if task_downstream.message_start_sent() {
                            let _ = task_downstream.send_ping().await;
                        }
                    }
                }
            };
            let tail = match outcome {
                AccountForwardOutcome::Response(response) => {
                    if !task_downstream.response_committed() {
                        task_downstream.mark_response_committed();
                    }
                    EarlyCommitTail::Stream(response.into_body().into_data_stream().boxed())
                }
                AccountForwardOutcome::FinalError(err) => {
                    if task_downstream.response_committed() {
                        tracing::warn!(
                            request_id = %task_request_id,
                            error_id = %task_error_id,
                            route_error_type = %err.route_error_type,
                            attempts = err.attempts.len(),
                            "account early-commit request failed after committing the stream; ending with an SSE error event"
                        );
                        early_commit_route::send_terminal_error_with_adapter(
                            adapter,
                            &task_downstream,
                            &task_error_id,
                            &task_request_id,
                        )
                        .await;
                    } else {
                        let _ = task_downstream.fail_before_response_commit(err.clone());
                    }
                    EarlyCommitTail::Done
                }
            };
            let _ = tail_sender.send(tail);
        });
        drop(downstream);
        let mut task_guard = EarlyCommitTaskGuard::new(task);
        match ready_receiver.await {
            Ok(EarlyCommitResponseReady::Committed) => {
                task_guard.detach();
                AccountForwardOutcome::Response(early_commit_response(
                    &request_id,
                    adapter,
                    receiver,
                    tail_receiver,
                ))
            }
            Ok(EarlyCommitResponseReady::Failed(error)) => AccountForwardOutcome::FinalError(error),
            Err(_) => AccountForwardOutcome::FinalError(AccountFinalError {
                status: StatusCode::BAD_GATEWAY,
                response_error_type: "bad_gateway".to_string(),
                route_error_type: "account_early_commit_start_failed".to_string(),
                message: "account early-commit response failed before commitment".to_string(),
                error_id,
                retryable: false,
                attempts: Vec::new(),
                pool_id: None,
                pool_name: None,
            }),
        }
    }

    pub(super) async fn forward_with_failover_inner(
        &self,
        config: AccountsConfig,
        route: DispatchRequest,
        preloaded_snapshot: Option<Result<Arc<Vec<Account>>, AccountSelectionUnavailable>>,
    ) -> AccountForwardOutcome {
        let mut route = route;
        if !config.enabled {
            self.record_external_failure(
                &route,
                None,
                Vec::new(),
                "account_disabled",
                "request route is disabled",
                synthetic_external_error_diagnostics(
                    &route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                ),
            );
            return AccountForwardOutcome::FinalError(AccountFinalError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                response_error_type: "service_unavailable".to_string(),
                route_error_type: "account_unavailable".to_string(),
                message: "request route is disabled".to_string(),
                error_id: route.ctx.error_id.clone(),
                retryable: false,
                attempts: Vec::new(),
                pool_id: None,
                pool_name: None,
            });
        }

        // 平台模型清单不为空且请求模型不在清单里：不选账号，直接按模型不可用拒绝。
        if route.resolution.is_unsupported() {
            return AccountForwardOutcome::FinalError(
                self.reject_model_not_found(&route, "model is not in the platform model list"),
            );
        }

        let payload_guard_retry_enabled = route.features.payload_guard_retry_config.is_some();
        let mut max_pool_attempts = if config.retry_max_attempts == 0 {
            None
        } else {
            Some(
                (config.retry_max_attempts as usize)
                    .saturating_add(usize::from(payload_guard_retry_enabled)),
            )
        };

        let mut excluded = HashSet::new();
        let mut attempts = Vec::new();
        let mut last_error: Option<(Account, AccountError)> = None;
        let mut queue_guard: Option<AccountQueueGuard> = None;
        let mut wait_started_at: Option<Instant> = None;
        let mut send_attempt_index = 0usize;
        let mut pool_attempt_index = 0usize;
        let mut same_pool_retry_counts: HashMap<u64, u32> = HashMap::new();
        let mut attempt_rejection = None;
        let mut preselected_pool: Option<Account> = None;
        let dispatch_deadline = external_dispatch_deadline(&route, &config);
        let authoritative_pools = match preloaded_snapshot {
            Some(snapshot) => snapshot,
            None => {
                self.load_authoritative_pool_snapshot_for_platform(route.ctx.facts.platform)
                    .await
            }
        };
        let authoritative_pools = match authoritative_pools {
            Ok(pools) => pools,
            Err(unavailable) => {
                let snapshot = selection_unavailable_snapshot(unavailable).availability;
                let context = snapshot.capacity_context();
                let (error_type, message) = external_capacity_error(context.reason);
                self.record_external_failure(
                    &route,
                    None,
                    Vec::new(),
                    error_type,
                    message,
                    synthetic_external_capacity_error_diagnostics(
                        &route,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "external_dispatch",
                        &config,
                        Some(&context),
                    ),
                );
                return AccountForwardOutcome::FinalError(external_capacity_final_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    error_type,
                    message,
                    &route.ctx.error_id,
                ));
            }
        };

        let (enabled_accounts, accepts_model) =
            model_precheck_facts(&authoritative_pools, &route, &config);
        let classifier = route.ctx.adapter.error_classifier();
        if classifier.model_precheck_rejects(enabled_accounts, accepts_model) {
            return AccountForwardOutcome::FinalError(
                self.reject_model_not_found(&route, "model rejected by route or account rules"),
            );
        }

        // The shared dispatch deadline bounds queueing and capacity waits (it is ~15 seconds from
        // request start). A pool that already failed *before any downstream output* has used that
        // time on the upstream, not in a queue; a bounded number of such pre-output failovers may
        // continue past the deadline so the request still lands on a working pool.
        let mut pre_output_failovers_left = ACCOUNT_PRE_OUTPUT_FAILOVERS_PAST_DEADLINE;
        let mut last_failure_was_pre_output = false;
        loop {
            if route
                .early_commit
                .as_ref()
                .is_some_and(|downstream| downstream.downstream_closed())
            {
                self.record_external_client_dropped(&route, None, attempts.clone());
                let gone = external_early_commit_downstream_gone_error(None);
                return AccountForwardOutcome::FinalError(
                    errors::external_final_error_from_error_with_adapter(
                        route.ctx.adapter,
                        None,
                        attempts,
                        &gone.err,
                        &route.ctx.error_id,
                    ),
                );
            }
            let past_dispatch_deadline =
                dispatch_deadline.is_some_and(|deadline| Instant::now() >= deadline);
            let pre_output_failover_allowed = past_dispatch_deadline
                && last_failure_was_pre_output
                && pre_output_failovers_left > 0
                && !route.ctx.budget.snapshot().downstream_committed;
            if past_dispatch_deadline && !pre_output_failover_allowed {
                // 已经有具体池的失败时，用它作为最终错误；合成的 deadline 错误会丢掉
                // attempts 和上游错误详情（与 synthetic capacity error 的处理一致）。
                if last_error.is_some() {
                    break;
                }
                return self.external_dispatch_deadline_outcome(&route, attempts, &config);
            }
            if pre_output_failover_allowed {
                pre_output_failovers_left -= 1;
                tracing::info!(
                    request_id = %route.ctx.request_id,
                    remaining = pre_output_failovers_left,
                    "account failed before output; failing over past the dispatch deadline"
                );
            }
            last_failure_was_pre_output = false;
            let mut capacity_waiter = self.capacity_signal(route.ctx.facts.platform).register();
            if max_pool_attempts.is_some_and(|max_attempts| pool_attempt_index >= max_attempts) {
                break;
            }
            if route.ctx.budget.available_attempts(0) == 0 {
                let snapshot = route.ctx.budget.snapshot();
                attempt_rejection = Some(if snapshot.downstream_committed {
                    InferenceAttemptRejection::DownstreamCommitted
                } else {
                    InferenceAttemptRejection::Exhausted
                });
                break;
            }
            let mut selection = match preselected_pool.take() {
                Some(pool) => PoolSelectionSnapshot {
                    selected_pool: Some(pool),
                    availability: PoolAvailabilitySnapshot::default(),
                    degraded_fallback_local_lease: false,
                },
                None => {
                    self.select_pool_for_route_from_snapshot(
                        &authoritative_pools,
                        &excluded,
                        &config,
                        &route,
                    )
                    .await
                }
            };
            let degraded_selection = (selection.selected_pool.is_none()
                && selection.availability.coordinator_unavailable)
                .then(|| {
                    self.select_degraded_fallback_local_pool_from_snapshot(
                        &authoritative_pools,
                        &excluded,
                        &route,
                        &config,
                    )
                })
                .flatten();
            if let Some(degraded_selection) = degraded_selection {
                tracing::warn!(
                    request_id = %route.ctx.request_id,

                    "账号 Redis coordinator 不可用，使用进程内有界 lease"
                );
                selection = degraded_selection;
            }
            if max_pool_attempts.is_none() {
                max_pool_attempts = Some(
                    selection
                        .availability
                        .default_retry_attempts(payload_guard_retry_enabled),
                );
            }
            let Some(pool) = selection.selected_pool else {
                let snapshot = selection.availability;
                if snapshot.has_temporary_unavailable_pool() {
                    match self
                        .handle_capacity_unavailable(
                            &route,
                            attempts.clone(),
                            &config,
                            snapshot.capacity_context(),
                            &mut queue_guard,
                            &mut wait_started_at,
                            &mut capacity_waiter,
                            dispatch_deadline,
                        )
                        .await
                    {
                        ExternalCapacityDecision::Retry => continue,
                        ExternalCapacityDecision::FinalError(err) => {
                            if last_error.is_some()
                                && should_defer_synthetic_capacity_error_to_last_pool_error(&err)
                            {
                                tracing::warn!(
                                    request_id = %route.ctx.request_id,
                                    error_id = %route.ctx.error_id,
                                    route_error_type = %err.route_error_type,
                                    "external dispatch produced a synthetic capacity error after concrete pool attempts; using the last concrete pool error for fallback"
                                );
                                break;
                            }
                            return AccountForwardOutcome::FinalError(err);
                        }
                    }
                }
                if snapshot.available_pools > 0 {
                    tracing::error!(
                        request_id = %route.ctx.request_id,
                        error_id = %route.ctx.error_id,
                        available_pools = snapshot.available_pools,
                        eligible_pools = snapshot.eligible_pools,
                        "account selector returned no pool despite available accounts"
                    );
                    let error_type = "account_selection_invariant";
                    let message = "Account selection was inconsistent with availability";
                    let context = snapshot.capacity_context();
                    self.record_external_failure(
                        &route,
                        None,
                        attempts.clone(),
                        error_type,
                        message,
                        synthetic_external_capacity_error_diagnostics(
                            &route,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "external_dispatch",
                            &config,
                            Some(&context),
                        ),
                    );
                    return AccountForwardOutcome::FinalError(AccountFinalError {
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        response_error_type: "service_unavailable".to_string(),
                        route_error_type: error_type.to_string(),
                        message: message.to_string(),
                        error_id: route.ctx.error_id.clone(),
                        retryable: false,
                        attempts,
                        pool_id: None,
                        pool_name: None,
                    });
                }
                break;
            };
            let pool_id = pool.id;
            let acquire_result = if selection.degraded_fallback_local_lease {
                self.acquire_degraded_fallback_local_pool(&pool, &config)
            } else {
                match self.acquire_pool_for_route(&pool, &config, &route).await {
                    PoolAcquireResult::Acquired(lease) => PoolAcquireResult::Acquired(lease),
                    PoolAcquireResult::Unavailable(unavailable)
                        if unavailable.reason == PoolCapacityWaitReason::CoordinatorUnavailable =>
                    {
                        tracing::warn!(
                            request_id = %route.ctx.request_id,
                            pool_id,
                            detail = unavailable.detail,
                            "账号 Redis coordinator 熔断已打开，改用进程内有界 lease"
                        );
                        self.acquire_degraded_fallback_local_pool(&pool, &config)
                    }
                    PoolAcquireResult::Unavailable(unavailable) => {
                        PoolAcquireResult::Unavailable(unavailable)
                    }
                }
            };
            let lease = match acquire_result {
                PoolAcquireResult::Acquired(lease) => lease,
                PoolAcquireResult::Unavailable(mut unavailable) => {
                    tracing::debug!(
                        pool_id,
                        reason = ?unavailable.reason,
                        detail = unavailable.detail,
                        exclude_pool_for_reselect = unavailable.exclude_pool_for_reselect,
                        "账号选中后并发 lease 未占用，本次请求尝试重选或按配置等待"
                    );
                    if unavailable.exclude_pool_for_reselect {
                        excluded.insert(pool_id);
                        let reselection = self
                            .select_pool_for_route_from_snapshot(
                                &authoritative_pools,
                                &excluded,
                                &config,
                                &route,
                            )
                            .await;
                        if reselection.availability.coordinator_unavailable {
                            unavailable = PoolAcquireUnavailable {
                                reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                                wait_for: None,
                                exclude_pool_for_reselect: false,
                                detail: "reselection_coordinator_error",
                            };
                        } else if let Some(next_pool) = reselection.selected_pool {
                            preselected_pool = Some(next_pool);
                            continue;
                        }
                        excluded.remove(&pool_id);
                    }
                    match self
                        .handle_capacity_unavailable(
                            &route,
                            attempts.clone(),
                            &config,
                            PoolCapacityWaitContext::from_unavailable(&unavailable),
                            &mut queue_guard,
                            &mut wait_started_at,
                            &mut capacity_waiter,
                            dispatch_deadline,
                        )
                        .await
                    {
                        ExternalCapacityDecision::Retry => continue,
                        ExternalCapacityDecision::FinalError(err) => {
                            if last_error.is_some()
                                && should_defer_synthetic_capacity_error_to_last_pool_error(&err)
                            {
                                tracing::warn!(
                                    request_id = %route.ctx.request_id,
                                    error_id = %route.ctx.error_id,
                                    route_error_type = %err.route_error_type,
                                    pool_id,
                                    "account acquire produced a synthetic capacity error after concrete pool attempts; using the last concrete pool error for fallback"
                                );
                                break;
                            }
                            return AccountForwardOutcome::FinalError(err);
                        }
                    }
                }
            };
            capacity_waiter.finish_acquired();
            drop(queue_guard.take());
            if dispatch_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                && !pre_output_failover_allowed
            {
                drop(lease);
                if last_error.is_some() {
                    break;
                }
                return self.external_dispatch_deadline_outcome(&route, attempts, &config);
            }
            let started = std::time::Instant::now();
            let current_attempt = send_attempt_index.saturating_add(1) as u32;
            let prepared = self.prepare_forward_once(&pool, &route, &config);
            let result = match prepared {
                Ok(prepared) => {
                    #[cfg(test)]
                    self.wait_at_dispatch_after_prepare_gate().await;
                    match self.validate_pool_dispatch_fence(&pool).await {
                        PoolDispatchFenceResult::Current => {}
                        PoolDispatchFenceResult::Changed => {
                            drop(lease);
                            excluded.insert(pool_id);
                            tracing::debug!(
                                pool_id,
                                expected_revision = pool.revision,
                                "账号在请求准备后、HTTP send 前发生配置变更，拒绝旧快照并重选"
                            );
                            continue;
                        }
                        PoolDispatchFenceResult::CoordinatorUnavailable(unavailable) => {
                            if self.local_mutation_dispatch_trusted(&pool) {
                                tracing::warn!(
                                    request_id = %route.ctx.request_id,
                                    pool_id = pool.id,
                                    pool_revision = pool.revision,

                                    unavailable_kind = unavailable.kind.as_str(),
                                    "账号 coordinator 与 dispatch fence 暂不可用，使用本进程刚提交的账号 revision 有界兜底"
                                );
                            } else {
                                drop(lease);
                                let snapshot =
                                    selection_unavailable_snapshot(unavailable).availability;
                                match self
                                    .handle_capacity_unavailable(
                                        &route,
                                        attempts.clone(),
                                        &config,
                                        snapshot.capacity_context(),
                                        &mut queue_guard,
                                        &mut wait_started_at,
                                        &mut capacity_waiter,
                                        dispatch_deadline,
                                    )
                                    .await
                                {
                                    ExternalCapacityDecision::Retry => continue,
                                    ExternalCapacityDecision::FinalError(err) => {
                                        if last_error.is_some()
                                            && should_defer_synthetic_capacity_error_to_last_pool_error(&err)
                                        {
                                            tracing::warn!(
                                                request_id = %route.ctx.request_id,
                                                error_id = %route.ctx.error_id,
                                                route_error_type = %err.route_error_type,
                                                pool_id = pool.id,
                                                "external dispatch fence produced a synthetic capacity error after concrete pool attempts; using the last concrete pool error for fallback"
                                            );
                                            break;
                                        }
                                        return AccountForwardOutcome::FinalError(err);
                                    }
                                }
                            }
                        }
                    }
                    self.dispatch_counters.record(pool.id);
                    self.forward_prepared_once(&pool, &route, lease, &config, prepared)
                        .await
                }
                Err(err) => {
                    drop(lease);
                    Err(err)
                }
            };
            match result {
                Ok(forwarded) => {
                    attempts.push(AccountAttempt {
                        attempt: current_attempt,
                        pool_id,
                        pool_name: pool.name.clone(),
                        outbound_model: forwarded.outbound_model.clone(),
                        status: Some(forwarded.response.status().as_u16()),
                        action: "success".to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        error_type: None,
                        error_message: None,
                        raw_upstream_error: None,
                    });
                    if route.is_stream() {
                        return AccountForwardOutcome::Response(
                            self.wrap_external_stream_usage_record(
                                forwarded.response,
                                ExternalStreamUsageRecordContext {
                                    config: config.clone(),
                                    route: route.clone(),
                                    pool,
                                    attempts: attempts.clone(),
                                    outbound_model: forwarded.outbound_model,
                                    outbound_body: forwarded.outbound_body,
                                    usage_capture: forwarded.stream_usage_capture,
                                    usage_projection: forwarded.stream_usage_projection,
                                },
                            ),
                        );
                    }
                    if let Some(projection) = forwarded.stream_usage_projection.as_ref() {
                        projection.record_success();
                    }
                    route.ctx.budget.mark_downstream_committed();
                    self.record_external_success(
                        &config,
                        &route,
                        &pool,
                        attempts.clone(),
                        forwarded.billing,
                        forwarded.downstream_stop_reason,
                    );
                    return AccountForwardOutcome::Response(forwarded.response);
                }
                Err(forward_err) => {
                    if let Some(rejection) = forward_err.attempt_rejection {
                        return self
                            .external_attempt_rejection_outcome(&route, attempts, rejection);
                    }
                    if forward_err.err.protocol_error
                        == Some(EXTERNAL_EARLY_COMMIT_CLIENT_GONE_REASON)
                    {
                        // 提前提交模式下客户端已断开：不换池、不计入池质量或冷却，按客户端断开记录。
                        attempts.push(AccountAttempt {
                            attempt: send_attempt_index.saturating_add(1) as u32,
                            pool_id,
                            pool_name: pool.name.clone(),
                            outbound_model: forward_err.outbound_model.clone(),
                            status: None,
                            action: "client_dropped".to_string(),
                            duration_ms: started.elapsed().as_millis() as u64,
                            error_type: Some("client_dropped".to_string()),
                            error_message: Some(forward_err.err.message.clone()),
                            raw_upstream_error: None,
                        });
                        self.record_external_client_dropped(&route, Some(&pool), attempts.clone());
                        return AccountForwardOutcome::FinalError(
                            errors::external_final_error_from_error_with_adapter(
                                route.ctx.adapter,
                                Some(&pool),
                                attempts,
                                &forward_err.err,
                                &route.ctx.error_id,
                            ),
                        );
                    }
                    send_attempt_index = send_attempt_index.saturating_add(1);
                    let outbound_model = forward_err.outbound_model;
                    let err = forward_err.err;
                    let cross_pool_retry = should_retry_external_cross_pool(&config, &err);
                    let action = if cross_pool_retry {
                        "retry_next"
                    } else {
                        "fail"
                    };
                    attempts.push(AccountAttempt {
                        attempt: current_attempt,
                        pool_id,
                        pool_name: pool.name.clone(),
                        outbound_model: outbound_model.clone(),
                        status: err.status.map(|status| status.as_u16()),
                        action: action.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        error_type: Some(
                            errors::error_type_for_external_error_with_adapter(
                                route.ctx.adapter,
                                &err,
                            )
                            .to_string(),
                        ),
                        error_message: Some(err.message.clone()),
                        raw_upstream_error: err.raw_upstream_error.clone(),
                    });
                    if let Some(retry_route) = should_retry_external_payload_guard(&route, &err)
                        .then(|| external_payload_guard_retry_route(&route))
                        .flatten()
                    {
                        if let Some(last) = attempts.last_mut() {
                            last.action = "payload_guard_retry".to_string();
                        }
                        route = retry_route;
                        excluded.clear();
                        same_pool_retry_counts.clear();
                        last_error = None;
                        continue;
                    }
                    let affects_account_health = !route
                        .ctx
                        .adapter
                        .error_classifier()
                        .is_client_request_error(&err);
                    let cooldown_hint = affects_account_health
                        .then(|| err.cooldown.clone())
                        .flatten();
                    // 被动质量采样：只有"上游质量相关"的错误才计入健康度。
                    // 下游请求自身非法（请求体/schema/超长）与客户端断开不污染账号。
                    if health::external_error_affects_pool_quality_with_adapter(
                        route.ctx.adapter,
                        &err,
                    ) {
                        self.record_pool_quality_sample(&config, pool_id, false, None, None);
                    }
                    if let Some((_, reason)) = &cooldown_hint
                        && should_record_account_soft_failure(reason)
                    {
                        // Keep the short-lived failure streak as a ranking
                        // signal, but never turn an ordinary transient
                        // failure into a pool-level cooldown.
                        let _ = self.record_account_soft_failure(pool_id, reason).await;
                    }
                    let same_pool_retry_count = same_pool_retry_counts.entry(pool_id).or_insert(0);
                    let same_pool_retry_limit =
                        retry_pipeline::same_pool_retry_limit_for_pool(&config, &pool, &err);
                    if *same_pool_retry_count < same_pool_retry_limit
                        && route.ctx.budget.available_attempts(0) > 0
                    {
                        *same_pool_retry_count = (*same_pool_retry_count).saturating_add(1);
                        if let Some(last) = attempts.last_mut() {
                            last.action = "retry_same_pool".to_string();
                        }
                        tracing::warn!(
                            request_id = %route.ctx.request_id,
                            error_id = %route.ctx.error_id,
                            pool_id,
                            pool_name = %pool.name,
                            status = err.status.map(|status| status.as_u16()),
                            same_pool_retry_count = *same_pool_retry_count,
                            same_pool_retry_max = same_pool_retry_limit,
                            "account retryable status will be retried on the same pool before cross-pool failover"
                        );
                        last_error = Some((pool.clone(), err));
                        if let Some(delay) = external_same_pool_retry_delay(&config) {
                            let delay = dispatch_deadline
                                .map(|deadline| {
                                    delay.min(deadline.saturating_duration_since(Instant::now()))
                                })
                                .unwrap_or(delay);
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                        }
                        preselected_pool = Some(pool);
                        continue;
                    }
                    if let Some((duration, reason)) = &cooldown_hint {
                        if reason == "model_mapping_miss" {
                            // Request-scoped mismatch: skip this pool for the current request, but
                            // do not cool down the pool globally for other models.
                        } else if reason == "model_unavailable" {
                            match config.model_unavailable_cooldown_mode {
                                ModelUnavailableCooldownMode::Disabled => {}
                                ModelUnavailableCooldownMode::Model => {
                                    let mut models = route.model_cooldown_candidates();
                                    if let Some(model) = outbound_model
                                        .as_deref()
                                        .and_then(normalize_account_model_cooldown_key_model)
                                        .filter(|model| {
                                            !models.iter().any(|existing| existing == model)
                                        })
                                    {
                                        models.push(model);
                                    }
                                    self.mark_pool_model_cooldowns(
                                        pool_id,
                                        *duration,
                                        reason.clone(),
                                        &models,
                                    )
                                    .await;
                                }
                                ModelUnavailableCooldownMode::Pool => {
                                    self.mark_pool_cooldown(pool_id, *duration, reason.clone())
                                        .await;
                                }
                            }
                        } else if should_mark_account_hard_cooldown(reason) {
                            self.mark_pool_cooldown(pool_id, *duration, reason.clone())
                                .await;
                        }
                    }
                    if affects_account_health && let Some(reason) = &err.auto_disable_reason {
                        self.auto_disable_pool_if_configured(&pool, &config, reason, &err.message)
                            .await;
                    }
                    if cross_pool_retry {
                        last_failure_was_pre_output =
                            external_error_is_pre_output_stream_failure(&err);
                        excluded.insert(pool_id);
                        last_error = Some((pool, err));
                        pool_attempt_index = pool_attempt_index.saturating_add(1);
                        continue;
                    }
                    let error_type =
                        errors::error_type_for_external_error_with_adapter(route.ctx.adapter, &err);
                    let response_error_type =
                        errors::anthropic_error_type_for_external_error_with_adapter(
                            route.ctx.adapter,
                            &err,
                        );
                    let (record_message, message_truncated) = external_error_record_message(&err);
                    let diagnostics = external_error_diagnostics(
                        &route,
                        &err,
                        response_error_type,
                        message_truncated,
                    );
                    self.record_external_failure(
                        &route,
                        Some(&pool),
                        attempts.clone(),
                        &error_type,
                        &record_message,
                        diagnostics,
                    );
                    return AccountForwardOutcome::FinalError(
                        errors::external_final_error_from_error_with_adapter(
                            route.ctx.adapter,
                            Some(&pool),
                            attempts,
                            &err,
                            &route.ctx.error_id,
                        ),
                    );
                }
            }
        }

        if let Some((pool, err)) = last_error {
            let error_type =
                errors::error_type_for_external_error_with_adapter(route.ctx.adapter, &err);
            let response_error_type = errors::anthropic_error_type_for_external_error_with_adapter(
                route.ctx.adapter,
                &err,
            );
            let (record_message, message_truncated) = external_error_record_message(&err);
            let diagnostics =
                external_error_diagnostics(&route, &err, response_error_type, message_truncated);
            self.record_external_failure(
                &route,
                Some(&pool),
                attempts.clone(),
                &error_type,
                &record_message,
                diagnostics,
            );
            return AccountForwardOutcome::FinalError(
                errors::external_final_error_from_error_with_adapter(
                    route.ctx.adapter,
                    Some(&pool),
                    attempts,
                    &err,
                    &route.ctx.error_id,
                ),
            );
        }

        if let Some(rejection) = attempt_rejection {
            return self.external_attempt_rejection_outcome(&route, attempts, rejection);
        }

        self.record_external_failure(
            &route,
            None,
            attempts.clone(),
            "account_unavailable",
            "No available external fallback pools",
            synthetic_external_error_diagnostics(
                &route,
                StatusCode::SERVICE_UNAVAILABLE,
                "external_dispatch",
            ),
        );
        AccountForwardOutcome::FinalError(AccountFinalError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            response_error_type: "service_unavailable".to_string(),
            route_error_type: "account_unavailable".to_string(),
            message: "No available external fallback pools".to_string(),
            error_id: route.ctx.error_id.clone(),
            retryable: false,
            attempts,
            pool_id: None,
            pool_name: None,
        })
    }

    pub(super) fn external_attempt_rejection_outcome(
        &self,
        route: &DispatchRequest,
        attempts: Vec<AccountAttempt>,
        rejection: InferenceAttemptRejection,
    ) -> AccountForwardOutcome {
        let reason = inference_attempt_rejection_reason(rejection);
        let record_message =
            format!("external dispatch rejected by request attempt policy: {reason}");
        self.record_external_failure(
            route,
            None,
            attempts.clone(),
            "inference_attempt_policy",
            &record_message,
            synthetic_external_error_diagnostics(route, StatusCode::SERVICE_UNAVAILABLE, reason),
        );
        AccountForwardOutcome::FinalError(external_attempt_rejection_final_error(route, attempts))
    }

    pub(super) fn external_dispatch_deadline_outcome(
        &self,
        route: &DispatchRequest,
        attempts: Vec<AccountAttempt>,
        config: &AccountsConfig,
    ) -> AccountForwardOutcome {
        let message = "Request dispatch deadline exceeded";
        self.record_external_failure(
            route,
            None,
            attempts.clone(),
            "account_deadline_exceeded",
            message,
            synthetic_external_capacity_error_diagnostics(
                route,
                StatusCode::SERVICE_UNAVAILABLE,
                "external_dispatch",
                config,
                None,
            ),
        );
        AccountForwardOutcome::FinalError(external_capacity_final_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "account_deadline_exceeded",
            message,
            &route.ctx.error_id,
        ))
    }
}

#[cfg(test)]
#[path = "failover_g4_effects_tests.rs"]
mod g4_effects_tests;
