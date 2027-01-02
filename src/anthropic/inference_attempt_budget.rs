use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_INFERENCE_UPSTREAM_MAX_ATTEMPTS: u32 = 4;
pub(crate) const MIN_INFERENCE_UPSTREAM_MAX_ATTEMPTS: u32 = 1;
pub(crate) const MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS: u32 = 32;
pub(crate) const DEFAULT_AUXILIARY_UPSTREAM_MAX_ATTEMPTS: u32 = 2;
pub(crate) const MIN_AUXILIARY_UPSTREAM_MAX_ATTEMPTS: u32 = 1;
pub(crate) const MAX_AUXILIARY_UPSTREAM_MAX_ATTEMPTS: u32 = 10;
pub(crate) const DEFAULT_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS: u32 = 16;
pub(crate) const MIN_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS: u32 = 1;
pub(crate) const MAX_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS: u32 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InferenceAttemptKind {
    LocalCredential,
    ExternalPool,
    Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InferenceAttemptRejection {
    PolicyBlocked,
    Exhausted,
    ReservedForFallback,
    DownstreamCommitted,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InferenceAttemptSnapshot {
    pub max_attempts: u32,
    pub consumed: u32,
    pub local_attempts: u32,
    pub external_attempts: u32,
    pub mcp_attempts: u32,
    pub exhausted: bool,
    pub downstream_committed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuxiliaryAttemptKind {
    TokenRefresh,
    ProfileDiscovery,
}

impl AuxiliaryAttemptKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::TokenRefresh => "token_refresh",
            Self::ProfileDiscovery => "profile_discovery",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuxiliaryAttemptSnapshot {
    pub max_attempts: u32,
    pub consumed: u32,
    pub token_refresh_attempts: u32,
    pub profile_discovery_attempts: u32,
    pub exhausted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AuxiliaryAttemptBudgetExhausted {
    pub(crate) kind: AuxiliaryAttemptKind,
    pub(crate) max_attempts: u32,
    pub(crate) consumed: u32,
}

impl std::fmt::Display for AuxiliaryAttemptBudgetExhausted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "auxiliary upstream attempt budget exhausted for {} ({}/{})",
            self.kind.as_str(),
            self.consumed,
            self.max_attempts
        )
    }
}

impl std::error::Error for AuxiliaryAttemptBudgetExhausted {}

#[derive(Debug)]
pub(crate) struct AuxiliaryAttemptBudget {
    max_attempts: u32,
    consumed: AtomicU32,
    token_refresh_attempts: AtomicU32,
    profile_discovery_attempts: AtomicU32,
}

impl AuxiliaryAttemptBudget {
    pub(crate) fn new(max_attempts: u32) -> Self {
        Self {
            max_attempts: max_attempts.clamp(
                MIN_AUXILIARY_UPSTREAM_MAX_ATTEMPTS,
                MAX_AUXILIARY_UPSTREAM_MAX_ATTEMPTS,
            ),
            consumed: AtomicU32::new(0),
            token_refresh_attempts: AtomicU32::new(0),
            profile_discovery_attempts: AtomicU32::new(0),
        }
    }

    /// Reserve immediately before one real auxiliary HTTP send. A rejected
    /// reservation never changes channel counters or credential health.
    pub(crate) fn reserve(
        &self,
        kind: AuxiliaryAttemptKind,
    ) -> Result<u32, AuxiliaryAttemptBudgetExhausted> {
        let next = self
            .consumed
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |consumed| {
                (consumed < self.max_attempts).then_some(consumed + 1)
            })
            .map(|previous| previous + 1)
            .map_err(|consumed| AuxiliaryAttemptBudgetExhausted {
                kind,
                max_attempts: self.max_attempts,
                consumed,
            })?;
        match kind {
            AuxiliaryAttemptKind::TokenRefresh => {
                self.token_refresh_attempts.fetch_add(1, Ordering::Relaxed);
            }
            AuxiliaryAttemptKind::ProfileDiscovery => {
                self.profile_discovery_attempts
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(next)
    }

    /// Reject work before it acquires process resources when no auxiliary send remains.
    ///
    /// This is only an advisory precheck. Concurrent callers must still call `reserve`
    /// immediately before the real HTTP send; that atomic reservation remains authoritative.
    pub(crate) fn ensure_available(
        &self,
        kind: AuxiliaryAttemptKind,
    ) -> Result<(), AuxiliaryAttemptBudgetExhausted> {
        let consumed = self.consumed.load(Ordering::Acquire);
        if consumed >= self.max_attempts {
            return Err(AuxiliaryAttemptBudgetExhausted {
                kind,
                max_attempts: self.max_attempts,
                consumed,
            });
        }
        Ok(())
    }

    pub(crate) fn available_attempts(&self) -> u32 {
        self.max_attempts
            .saturating_sub(self.consumed.load(Ordering::Acquire))
    }

    pub(crate) fn snapshot(&self) -> AuxiliaryAttemptSnapshot {
        let consumed = self.consumed.load(Ordering::Acquire);
        AuxiliaryAttemptSnapshot {
            max_attempts: self.max_attempts,
            consumed,
            token_refresh_attempts: self.token_refresh_attempts.load(Ordering::Acquire),
            profile_discovery_attempts: self.profile_discovery_attempts.load(Ordering::Acquire),
            exhausted: consumed >= self.max_attempts,
        }
    }
}

pub(crate) type RetryHandoffReadiness =
    Arc<dyn Fn() -> futures::future::BoxFuture<'static, bool> + Send + Sync>;

struct LocalRetryHandoffPolicy {
    failures: u32,
    readiness: RetryHandoffReadiness,
}

impl std::fmt::Debug for LocalRetryHandoffPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalRetryHandoffPolicy")
            .field("failures", &self.failures)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(crate) struct InferenceAttemptBudget {
    pub(crate) forced_dispatch: OnceLock<Arc<super::forced_dispatch::ForcedDispatchState>>,
    pub(crate) usage_recorded: Arc<AtomicBool>,
    /// 请求级发送上限。
    ///
    /// 常规路径构造后即固定在 `1..=32`；狂暴模式会通过
    /// [`raise_max_attempts_for_berserk`] 一次性抬高到 `账号×端点×轮数`，
    /// 因此这里必须是原子的。抬高只放宽计数上限，`reserve` 的
    /// 「下游已提交」「为 fallback 预留」两条语义完全不受影响。
    max_attempts: AtomicU32,
    state: AtomicU32,
    local_attempts: AtomicU32,
    external_attempts: AtomicU32,
    mcp_attempts: AtomicU32,
    exhausted: AtomicBool,
    auxiliary: Arc<AuxiliaryAttemptBudget>,
    started_at: Instant,
    request_id: String,
    final_usage_recorded: AtomicBool,
    deferred_usage: Mutex<Option<DeferredUsage>>,
    reschedule_started: AtomicBool,
    frozen_provider_config: OnceLock<Arc<crate::model::config::Config>>,
    dispatch_deadline: OnceLock<Instant>,
    first_output_deadline: OnceLock<Instant>,
    semantic_output_seen: AtomicBool,
    local_retry_handoff: Mutex<Option<LocalRetryHandoffPolicy>>,
    /// Request entry route (e.g. `/cc/v1/messages`) used to apply per-credential route
    /// rules on every local dispatch of this request, including stream retries and MCP calls.
    dispatch_route: OnceLock<String>,
    screening_metadata: OnceLock<serde_json::Value>,
    thinking_policy_metadata: OnceLock<serde_json::Value>,
    external_only: AtomicBool,
    pool_screening: OnceLock<Arc<super::pool_screening::RequestPoolScreening>>,
    external_refusal: OnceLock<crate::kiro::model::events::MetadataEvent>,
    policy_stopped: AtomicBool,
    protection: OnceLock<Arc<super::session_protection::ProtectionContext>>,
    risk_error: OnceLock<super::risk_error::RiskError>,
    handling_fee: OnceLock<Arc<super::handling_fee::HandlingFeeState>>,
    /// 本请求内已经空回（只有 usage/metadata、零帧或空响应体）的本地账号。同一请求后续派发
    /// 跳过它们；是否另外冷却由全局开关 `credentialEmptyTurnCooldownEnabled` 决定。
    empty_turn_credential_ids: Mutex<HashSet<u64>>,
    pub(crate) slot_dispatch: Mutex<Option<Arc<crate::kiro::slots::bridge::SlotDispatch>>>,
    /// Once a daemon may have accepted a prompt, only an explicit refusal
    /// before output can authorize sending it again.
    pub(crate) slot_sent: AtomicBool,
    credential_dispatch_elapsed_ms: AtomicU64,
    upstream_header_wait_ms: AtomicU64,
    /// Credentials selected for this request so far, so a request cancelled before the
    /// upstream answered can still be attributed in its usage record.
    attribution: Arc<crate::kiro::call_trace::McpCallAttributionSink>,
}

struct DeferredUsage {
    recorder: Arc<super::usage::UsageRecorder>,
    record: Box<super::usage::UsageRecord>,
    consumed_at_defer: u32,
}

impl std::fmt::Debug for DeferredUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeferredUsage").finish_non_exhaustive()
    }
}

const DOWNSTREAM_COMMITTED_BIT: u32 = 1 << 31;
const CONSUMED_MASK: u32 = DOWNSTREAM_COMMITTED_BIT - 1;

impl InferenceAttemptBudget {
    #[cfg(test)]
    pub(crate) fn new(max_attempts: u32) -> Self {
        Self::with_auxiliary_max_attempts(max_attempts, DEFAULT_AUXILIARY_UPSTREAM_MAX_ATTEMPTS)
    }

    pub(crate) fn with_auxiliary_max_attempts(
        max_attempts: u32,
        auxiliary_max_attempts: u32,
    ) -> Self {
        Self {
            max_attempts: AtomicU32::new(max_attempts.clamp(
                MIN_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
                MAX_INFERENCE_UPSTREAM_MAX_ATTEMPTS,
            )),
            forced_dispatch: OnceLock::new(),
            usage_recorded: Arc::new(AtomicBool::new(false)),
            state: AtomicU32::new(0),
            local_attempts: AtomicU32::new(0),
            external_attempts: AtomicU32::new(0),
            mcp_attempts: AtomicU32::new(0),
            exhausted: AtomicBool::new(false),
            auxiliary: Arc::new(AuxiliaryAttemptBudget::new(auxiliary_max_attempts)),
            started_at: Instant::now(),
            request_id: super::envelope::request_id(),
            final_usage_recorded: AtomicBool::new(false),
            deferred_usage: Mutex::new(None),
            reschedule_started: AtomicBool::new(false),
            frozen_provider_config: OnceLock::new(),
            dispatch_deadline: OnceLock::new(),
            first_output_deadline: OnceLock::new(),
            semantic_output_seen: AtomicBool::new(false),
            local_retry_handoff: Mutex::new(None),
            dispatch_route: OnceLock::new(),
            screening_metadata: OnceLock::new(),
            thinking_policy_metadata: OnceLock::new(),
            external_only: AtomicBool::new(false),
            pool_screening: OnceLock::new(),
            external_refusal: OnceLock::new(),
            policy_stopped: AtomicBool::new(false),
            protection: OnceLock::new(),
            risk_error: OnceLock::new(),
            handling_fee: OnceLock::new(),
            empty_turn_credential_ids: Mutex::new(HashSet::new()),
            slot_dispatch: Mutex::new(None),
            slot_sent: AtomicBool::new(false),
            credential_dispatch_elapsed_ms: AtomicU64::new(0),
            upstream_header_wait_ms: AtomicU64::new(0),
            attribution: Arc::default(),
        }
    }

    pub(crate) fn claim_final_usage(&self) -> bool {
        // Legacy technical rescue historically replaces a zero-delivery
        // intermediate record. Explicit mode defers those rows, so every path
        // (including cancellation guards) has one atomic settlement owner.
        if self.pool_screening().is_none() {
            self.final_usage_recorded.store(true, Ordering::Release);
            return true;
        }
        !self.final_usage_recorded.swap(true, Ordering::AcqRel)
    }
    /// An external technical failure can still be rescued by local dispatch.
    /// Keep its provisional bill outside all recorder/KeyLimiter sinks until
    /// the request either terminates here or another owner records the result.
    pub(crate) fn defer_usage(
        &self,
        recorder: Arc<super::usage::UsageRecorder>,
        record: super::usage::UsageRecord,
    ) {
        self.reschedule_started.store(false, Ordering::Release);
        *self.deferred_usage.lock() = Some(DeferredUsage {
            recorder,
            record: Box::new(record),
            consumed_at_defer: self.snapshot().consumed,
        });
    }
    /// Entry/media/conversion rejects after a real source send are business
    /// terminal candidates, not an independent sampled zero-usage request.
    pub(crate) fn defer_pre_usage_rejection(
        &self,
        recorder: Arc<super::usage::UsageRecorder>,
        mut record: super::usage::UsageRecord,
    ) {
        record.id = self.request_id.clone();
        record.external_attempts = self.merge_deferred_external_attempts(record.external_attempts);
        let previous = self.deferred_usage.lock().take();
        let consumed_at_defer = previous
            .as_ref()
            .map(|pending| pending.consumed_at_defer)
            .unwrap_or_else(|| self.snapshot().consumed);
        if let Some(previous) = previous {
            let mut source = *previous.record;
            let mut metadata = source
                .error_metadata
                .take()
                .unwrap_or_else(|| serde_json::json!({}));
            // The new rejection has no upstream consumption of its own. Save
            // the physical source identity before target routing/error fields
            // replace it, and retain every component of that source bill.
            let source_billing = metadata
                .get("preDispatchBilling")
                .cloned()
                .unwrap_or_else(|| {
                    let previous_fee = metadata.get("upstreamTokenSurcharge");
                    let base_output = previous_fee
                        .and_then(|fee| fee.get("rawOutputTokens"))
                        .and_then(serde_json::Value::as_i64)
                        .and_then(|tokens| i32::try_from(tokens).ok())
                        .unwrap_or(source.output_tokens);
                    let fee_cost = previous_fee
                        .and_then(|fee| {
                            Some(
                                fee.get("addedOutputTokens")?.as_f64()?
                                    * fee.get("outputCostPerToken")?.as_f64()?,
                            )
                        })
                        .unwrap_or(0.0);
                    serde_json::json!({
                        "billingOwner":"prior_attempt", "targetUpstreamSent":false,
                        "sourceCredentialId":source.credential_id,
                        "sourceCredentialLabel":source.credential_label,
                        "sourceExternalPoolId":source.external_pool_id,
                        "sourceExternalPoolName":source.external_pool_name,
                        "sourceRouteKind":source.route_kind,
                        "sourceRawUsage":source.raw_usage,
                        "sourcePricingModel":source.pricing_model,
                        "sourceBaseCostUsd":(source.estimated_cost_usd-fee_cost).max(0.0),
                        "sourceBaseOutputTokens":base_output,
                        "sourceInputTokens":source.compat_input_tokens,
                        "sourceCacheReadInputTokens":source.cache_read_input_tokens,
                        "sourceCacheCreationInputTokens":source.cache_creation_input_tokens,
                        "sourceCacheCreation5mInputTokens":source.cache_creation_5m_input_tokens,
                        "sourceCacheCreation1hInputTokens":source.cache_creation_1h_input_tokens,
                    })
                });
            if let Some(serde_json::Value::Object(target)) = record.error_metadata.take()
                && let Some(source) = metadata.as_object_mut()
            {
                source.extend(target);
            }
            metadata["preDispatchBilling"] = source_billing;
            record.error_metadata = Some(metadata);
            record.latency_trace = source.latency_trace;
            record.credential_id = source.credential_id;
            record.credential_label = source.credential_label;
            record.credential_attempts = source.credential_attempts;
            record.upstream_model = source.upstream_model;
            record.external_outbound_model = source.external_outbound_model;
            record.upstream_response_model = source.upstream_response_model;
            record.usage_source = source.usage_source;
            record.raw_usage = source.raw_usage;
            record.total_input_tokens = source.total_input_tokens;
            record.compat_input_tokens = source.compat_input_tokens;
            record.billable_input_tokens = source.billable_input_tokens;
            record.output_tokens = source.output_tokens;
            record.cache_read_input_tokens = source.cache_read_input_tokens;
            record.cache_creation_input_tokens = source.cache_creation_input_tokens;
            record.cache_creation_5m_input_tokens = source.cache_creation_5m_input_tokens;
            record.cache_creation_1h_input_tokens = source.cache_creation_1h_input_tokens;
            record.estimated_cost_usd = source.estimated_cost_usd;
            record.original_cost_usd = source.original_cost_usd;
            record.kiro_metering_usage = source.kiro_metering_usage;
            record.pricing_available = source.pricing_available;
            record.pricing_model = source.pricing_model;
            record.external_pool_billing = source.external_pool_billing;
            record.usage_projection_applied = source.usage_projection_applied;
            record.simulated = source.simulated;
            if record.model.trim().is_empty() || record.model == "unknown" {
                record.model = source.model;
            }
        }
        record.duration_ms = self.started_at.elapsed().as_millis() as u64;
        record.response_latency_ms = Some(record.duration_ms);
        record
            .latency_trace
            .get_or_insert_with(Default::default)
            .inference_attempts = Some(self.snapshot());
        for attempt in self.attribution.snapshot_for_client_drop().attempts {
            if !record.credential_attempts.contains(&attempt) {
                record.credential_attempts.push(attempt);
            }
        }
        record.route_kind = Some(super::usage::UsageRouteKind::LocalCredential);
        record.route_subtype = Some(super::usage::UsageRouteSubtype::LocalRescueAfterExternal);
        record.local_attempted = Some(true);
        record.error_metadata = self.merge_screening_metadata(record.error_metadata);
        if let Some(metadata) = record
            .error_metadata
            .as_mut()
            .and_then(serde_json::Value::as_object_mut)
        {
            metadata.insert("sampled".into(), serde_json::json!(false));
            metadata.insert("observedCount".into(), serde_json::json!(1));
            metadata.insert("observedCountIsExact".into(), serde_json::json!(true));
        }
        *self.deferred_usage.lock() = Some(DeferredUsage {
            recorder,
            record: Box::new(record),
            consumed_at_defer,
        });
        self.reschedule_started.store(true, Ordering::Release);
    }
    #[allow(dead_code)]
    pub(crate) fn needs_pre_usage_terminal_projection(&self) -> bool {
        !self.has_final_usage()
            && self.reschedule_started.load(Ordering::Acquire)
            && self.deferred_usage.lock().as_ref().is_some_and(|pending| {
                // A later local retry can start dispatch again after its first
                // real send. That must not revive a still-pending older source
                // bill as though the target had never been sent.
                pending.consumed_at_defer == self.snapshot().consumed
            })
    }
    /// The actual proxy-generated early response owns status/type/message.
    /// This covers every pre-dispatch exit, even one without attributed usage.
    #[allow(dead_code)]
    pub(crate) fn project_pre_usage_terminal(
        &self,
        status: u16,
        error_type: Option<&str>,
        message: Option<&str>,
        pricing: &super::pricing::PricingCatalog,
    ) {
        let mut pending = self.deferred_usage.lock();
        let Some(pending) = pending.as_mut() else {
            return;
        };
        let record = &mut pending.record;
        // No target request was sent. Preserve the already consumed source
        // usage, with explicit attribution, rather than relabeling it as a
        // target consumption or replacing its base cost with just the fee.
        let previous_fee = record
            .error_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("upstreamTokenSurcharge"));
        let base_output = previous_fee
            .and_then(|fee| fee.get("rawOutputTokens"))
            .and_then(serde_json::Value::as_i64)
            .and_then(|tokens| i32::try_from(tokens).ok())
            .unwrap_or(record.output_tokens);
        let previous_fee_cost = previous_fee
            .and_then(|fee| {
                Some(
                    fee.get("addedOutputTokens")?.as_f64()?
                        * fee.get("outputCostPerToken")?.as_f64()?,
                )
            })
            .unwrap_or(0.0);
        let metadata = record
            .error_metadata
            .get_or_insert_with(|| serde_json::json!({}));
        // This is a new, locally generated terminal without a target send.
        // Keep the source's real usage/cost below, but never leave an applied
        // surcharge audit from an earlier refusal on this technical outcome.
        if let Some(metadata) = metadata.as_object_mut() {
            metadata.remove("upstreamTokenSurcharge");
        }
        if metadata.get("preDispatchBilling").is_none() {
            metadata["preDispatchBilling"] = serde_json::json!({
                "billingOwner":"prior_attempt", "targetUpstreamSent":false,
                "sourceCredentialId":record.credential_id,
                "sourceExternalPoolId":record.external_pool_id,
                "sourceRouteKind":record.route_kind,
                "sourceRawUsage":record.raw_usage,
                "sourcePricingModel":record.pricing_model,
                "sourceBaseCostUsd":(record.estimated_cost_usd-previous_fee_cost).max(0.0),
                "sourceBaseOutputTokens":base_output,
                "sourceInputTokens":record.compat_input_tokens,
                "sourceCacheReadInputTokens":record.cache_read_input_tokens,
                "sourceCacheCreationInputTokens":record.cache_creation_input_tokens,
                "sourceCacheCreation5mInputTokens":record.cache_creation_5m_input_tokens,
                "sourceCacheCreation1hInputTokens":record.cache_creation_1h_input_tokens,
            });
        }
        let source_billing = &metadata["preDispatchBilling"];
        let base_output = source_billing["sourceBaseOutputTokens"]
            .as_i64()
            .and_then(|tokens| i32::try_from(tokens).ok())
            .unwrap_or(base_output);
        record.output_tokens = base_output;
        record.estimated_cost_usd = source_billing["sourceBaseCostUsd"].as_f64().unwrap_or(0.0);
        record.status = super::usage::UsageRecordStatus::Error;
        record.id = self.request_id.clone();
        record.error_status_code = Some(status);
        record.public_error_status_code = Some(status);
        record.public_error_type = error_type.map(str::to_string);
        record.public_error_message = message.map(str::to_string);
        record.error_type = Some(error_type.unwrap_or("request_rejection").into());
        record.error_message = message.map(str::to_string);
        record.error_detail = Some(format!(
            "pre_dispatch_terminal status={status}: {}: {}",
            error_type.unwrap_or("request_rejection"),
            message.unwrap_or("request rejected before target dispatch")
        ));
        record.error_source = Some("local_pre_dispatch".into());
        record.raw_upstream_error = None;
        record.external_pool_id = None;
        record.external_pool_name = None;
        let external_target = self.pool_screening().and_then(|policy| policy.target())
            == Some(super::pool_screening::PoolSide::External);
        record.route_kind = Some(if external_target {
            super::usage::UsageRouteKind::ExternalPool
        } else {
            super::usage::UsageRouteKind::LocalCredential
        });
        record.route_subtype = Some(if external_target {
            super::usage::UsageRouteSubtype::ExternalFallbackAfterLocalAttempts
        } else {
            super::usage::UsageRouteSubtype::LocalRescueAfterExternal
        });
        record.local_attempted = Some(true);
        record.duration_ms = self.started_at.elapsed().as_millis() as u64;
        record.response_latency_ms = Some(record.duration_ms);
        record
            .latency_trace
            .get_or_insert_with(Default::default)
            .inference_attempts = Some(self.snapshot());
        if let Some(fee) = self.handling_fee() {
            // A source refusal cannot authorize charging a local validation,
            // capacity, timeout or cancellation terminal with no target send.
            fee.clear_current_charge_eligibility();
        }
        record.error_metadata = self.merge_screening_metadata(record.error_metadata.take());
        self.settle_screening_charge(record, pricing);
    }
    pub(crate) fn merge_deferred_external_attempts(
        &self,
        mut attempts: Vec<super::usage::ExternalPoolAttempt>,
    ) -> Vec<super::usage::ExternalPoolAttempt> {
        if let Some(pending) = self.deferred_usage.lock().as_ref() {
            let mut merged = pending.record.external_attempts.clone();
            for attempt in attempts.drain(..) {
                if !merged.contains(&attempt) {
                    merged.push(attempt);
                }
            }
            return merged;
        }
        attempts
    }
    #[allow(dead_code)]
    pub(crate) fn finish_deferred_usage(&self, stream_body_owns_result: bool) {
        if stream_body_owns_result && !self.has_final_usage() {
            return;
        }
        let pending = self.deferred_usage.lock().take();
        if !self.has_final_usage()
            && let Some(mut pending) = pending
            && self.claim_final_usage()
        {
            if let Some(fee) = self.handling_fee() {
                fee.finalize_without_charge("deferred_non_billable_terminal");
                if let Some(assessment) = fee.assessment() {
                    pending
                        .record
                        .error_metadata
                        .get_or_insert_with(|| serde_json::json!({}))["handlingFeeAssessment"] =
                        assessment;
                }
            }
            pending.recorder.record(*pending.record);
        }
    }
    /// Begin scheduling the next attempt, before queue acquisition or deadline
    /// checks. Even a zero-send target owns its technical terminal result;
    /// historical source fee evidence must not project that result as success.
    pub(crate) fn begin_retry_dispatch(&self) {
        if self.snapshot().consumed > 0 {
            if self.pool_screening().is_some() {
                self.reschedule_started.store(true, Ordering::Release);
            }
            // Fee ownership follows every physical attempt, including Legacy.
            // Keep any deferred source usage unchanged; clearing eligibility
            // must not relabel consumed source tokens as an unsent target.
            if let Some(fee) = self.handling_fee() {
                fee.begin_new_attempt();
            }
        }
    }
    #[allow(dead_code)]
    pub(crate) fn begin_risk_handoff_usage(&self) {
        self.final_usage_recorded.store(false, Ordering::Release);
        if let Some(fee) = self.handling_fee() {
            fee.begin_risk_handoff();
        }
    }
    pub(crate) fn has_final_usage(&self) -> bool {
        self.final_usage_recorded.load(Ordering::Acquire)
    }
    #[allow(dead_code)]
    pub(crate) fn freeze_provider_config(&self, config: Arc<crate::model::config::Config>) {
        let _ = self.frozen_provider_config.set(config);
    }
    pub(crate) fn provider_config(&self) -> Option<Arc<crate::model::config::Config>> {
        self.frozen_provider_config.get().cloned()
    }
    pub(crate) fn request_id(&self) -> &str {
        &self.request_id
    }
    #[allow(dead_code)]
    pub(crate) fn set_pool_screening(
        &self,
        policy: Arc<super::pool_screening::RequestPoolScreening>,
    ) {
        let _ = self.pool_screening.set(policy);
    }
    pub(crate) fn pool_screening(
        &self,
    ) -> Option<&Arc<super::pool_screening::RequestPoolScreening>> {
        self.pool_screening.get()
    }
    pub(crate) fn pool_control(&self) -> Option<super::pool_screening::PoolScreeningControl> {
        self.pool_screening().and_then(|p| p.pending())
    }
    pub(crate) fn settle_screening_charge(
        &self,
        record: &mut super::usage::UsageRecord,
        pricing: &super::pricing::PricingCatalog,
    ) {
        if record.status != super::usage::UsageRecordStatus::Error {
            return;
        }
        let Some(fee) = self.handling_fee() else {
            return;
        };
        let Some(control) = self.pool_control().filter(|control| control.to.is_none()) else {
            return;
        };
        if self
            .pool_screening()
            .is_some_and(|policy| policy.public_committed.load(Ordering::Acquire))
        {
            return;
        }
        fee.charge_screening(
            control.cause,
            &control.public_risk(),
            pricing,
            &record.model,
            record.output_tokens,
        );
        fee.apply_screening_charge(record);
    }
    pub(crate) async fn gate_pool(
        &self,
        side: super::pool_screening::PoolSide,
    ) -> Result<(), super::pool_screening::PoolScreeningControl> {
        let Some(policy) = self.pool_screening() else {
            return Ok(());
        };
        let result = policy.gate(side, self.protection()).await;
        if let Err(control) = &result {
            self.set_risk_error(control.public_risk());
            if control.to.is_none() {
                self.stop_for_policy();
            }
        }
        result
    }
    pub(crate) fn policy_interrupted(&self) -> bool {
        self.policy_stopped() || self.pool_control().is_some()
    }
    pub(crate) fn permits_pool(&self, side: super::pool_screening::PoolSide) -> bool {
        self.pool_screening().is_none_or(|p| p.permits(side))
    }
    /// Frozen content policy; independent account-health cooldowns and fees do
    /// not gain permission to perform content actions through this accessor.
    pub(crate) fn content_policy(
        &self,
        side: super::pool_screening::PoolSide,
    ) -> Option<&crate::model::request_screening::SessionProtectionConfig> {
        if let Some(policy) = self.pool_screening() {
            return policy
                .applies(side)
                .then_some(&policy.config.session_protection);
        }
        self.protection().map(|p| &p.config)
    }

    pub(crate) fn screening_evidence(&self) -> Option<serde_json::Value> {
        self.pool_screening()
            .and_then(|policy| policy.metadata())
            .or_else(|| self.screening_metadata.get().cloned())
    }

    /// A missing answer is a review lead only. It must not cause a session
    /// hold, an account action, a transfer, or a handling fee.
    pub(crate) fn record_empty_response(
        &self,
        side: super::pool_screening::PoolSide,
        credential: Option<u64>,
        detail: &str,
        external: Option<(u64, &str)>,
    ) {
        if self.content_policy(side).is_none()
            || self.policy_interrupted()
            || self.protection().is_none()
        {
            return;
        }
        let data = serde_json::json!({
            "riskKind": "empty_response", "signals":["empty_response"],
            "inputViolationProven":false, "poolSide":side,
            "reason":detail.chars().take(240).collect::<String>(),
            "externalPoolId":external.map(|p| p.0),"externalPoolName":external.map(|p| p.1),
            "requestScreening":self.screening_evidence(),
        });
        self.queue_screening_observation(credential, "upstream_empty", data);
    }

    fn queue_screening_observation(
        &self,
        credential: Option<u64>,
        source: &'static str,
        data: serde_json::Value,
    ) {
        let Some(context) = self.protection().cloned() else {
            return;
        };
        let request = self.request_id.clone();
        if !crate::kiro::token_manager::storage_task::spawn_best_effort_storage_task(
            "screening observation",
            async move {
                context
                    .record(&request, credential, source, data, false)
                    .await?;
                Ok(())
            },
        ) {
            tracing::warn!(source,request_id=%self.request_id,"screening observation queue full");
        }
    }

    pub(crate) fn observe_upstream_refusal(
        &self,
        side: super::pool_screening::PoolSide,
        metadata: &crate::kiro::model::events::MetadataEvent,
    ) -> bool {
        if let Some(fee) = self.handling_fee() {
            fee.observe_trusted(metadata);
        }
        self.apply_upstream_refusal(side, metadata)
    }

    /// External fee provenance is the original JSON error envelope. Derived
    /// CONTENT_FILTERED metadata is for actions only, never another fee probe.
    pub(crate) fn observe_classified_external_refusal(
        &self,
        metadata: &crate::kiro::model::events::MetadataEvent,
        pool_id: u64,
        pool_name: &str,
    ) {
        let side = super::pool_screening::PoolSide::External;
        if self.content_policy(side).is_none() {
            return;
        }
        if self.apply_upstream_refusal(side, metadata) {
            let _ = self.external_refusal.set(metadata.clone());
        } else {
            self.record_external_refusal(metadata, pool_id, pool_name);
        }
    }

    pub(crate) fn record_external_refusal(
        &self,
        metadata: &crate::kiro::model::events::MetadataEvent,
        pool_id: u64,
        pool_name: &str,
    ) {
        if self
            .content_policy(super::pool_screening::PoolSide::External)
            .is_none()
            || self.protection().is_none()
        {
            return;
        }
        let data = self.external_refusal_data(metadata, pool_id, pool_name);
        self.queue_screening_observation(None, "external_upstream_refusal", data);
    }

    fn external_refusal_data(
        &self,
        metadata: &crate::kiro::model::events::MetadataEvent,
        pool_id: u64,
        pool_name: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "upstreamRefusal": metadata, "poolSide":"external", "inputViolationProven": false,
            "signals": super::session_protection::refusal_signals(metadata),
            "matchedErrorMarkers": metadata.matched_error_markers,
            "localScreeningMiss": !metadata.model_access_restricted() && metadata.upstream_error.is_none(),
            "riskKind": if metadata.model_access_restricted() { "model_access_restricted" }
                else if metadata.upstream_error.is_some() { "upstream_error_marker" } else { "content_refusal" },
            "poolScreening": self.screening_evidence(),
            "externalPoolId": pool_id, "externalPoolName": pool_name,
        })
    }

    pub(crate) fn external_policy_incident(
        &self,
        pool_id: u64,
        pool_name: &str,
        risk: &super::risk_error::RiskError,
        raw: Option<&crate::common::upstream_error::RawUpstreamError>,
    ) -> serde_json::Value {
        let mut data = self.external_refusal_data(
            self.external_refusal.get().unwrap_or(&Default::default()),
            pool_id,
            pool_name,
        );
        data["riskError"] = serde_json::json!(risk);
        data["rawUpstreamError"] = serde_json::json!(raw);
        data
    }

    fn apply_upstream_refusal(
        &self,
        side: super::pool_screening::PoolSide,
        metadata: &crate::kiro::model::events::MetadataEvent,
    ) -> bool {
        let Some(config) = self.content_policy(side) else {
            return false;
        };
        let session_block = config.enabled
            && (metadata.session_block_signal(
                config.block_content_filtered_session,
                config.block_cyber_session,
                config.block_model_access_restricted_session,
            ) || (config.block_matched_error_session
                && !metadata.matched_error_markers.is_empty()));
        let account_disable = metadata
            .account_protection_tag(
                config.enabled && config.disable_selected_model_account,
                config.enabled && config.disable_model_access_restricted_account,
            )
            .is_some();
        if !(session_block || account_disable) {
            return false;
        }
        let risk = super::risk_error::RiskError::from_metadata(metadata)
            .with_policy_stop(true)
            .with_non_retryable_request(config.non_retryable_upstream_refusal);
        if let Some(policy) = self.pool_screening() {
            policy.set_upstream_hold(session_block);
            let control = policy.control(side, "authoritative_upstream", risk);
            self.set_risk_error(control.public_risk());
            if control.to.is_none() {
                self.stop_for_policy();
            }
        } else {
            self.set_risk_error(risk);
            self.stop_for_policy();
        }
        true
    }

    pub(crate) fn restrict_to_external(&self) {
        self.external_only.store(true, Ordering::Release);
    }

    /// One clock for the whole business request, including internal retries and
    /// channel handoffs. Zero keeps the existing disabled configuration.
    pub(crate) fn set_first_output_deadline_after(&self, timeout_secs: u64) {
        if timeout_secs == 0 {
            return;
        }
        if let Some(deadline) = self
            .started_at
            .checked_add(Duration::from_secs(timeout_secs))
        {
            let _ = self.first_output_deadline.set(deadline);
        }
    }

    /// Unlike downstream commitment, this is satisfied only by actual content,
    /// reasoning or a tool call. message_start and ping must not clear it.
    pub(crate) fn mark_semantic_output(&self) {
        self.semantic_output_seen.store(true, Ordering::Release);
    }

    pub(crate) fn first_output_deadline(&self) -> Option<Instant> {
        if self.semantic_output_seen.load(Ordering::Acquire) {
            return None;
        }
        self.first_output_deadline.get().copied()
    }

    /// None means disabled/satisfied; Some(ZERO) means expired, not disabled.
    pub(crate) fn remaining_first_output_timeout(&self) -> Option<Duration> {
        self.first_output_deadline()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn set_protection(
        &self,
        context: Arc<super::session_protection::ProtectionContext>,
    ) {
        let _ = self.protection.set(context);
    }

    pub(crate) fn protection(&self) -> Option<&Arc<super::session_protection::ProtectionContext>> {
        self.protection.get()
    }

    pub(crate) fn set_handling_fee(&self, fee: Arc<super::handling_fee::HandlingFeeState>) {
        let _ = self.handling_fee.set(fee);
    }

    pub(crate) fn handling_fee(&self) -> Option<&Arc<super::handling_fee::HandlingFeeState>> {
        self.handling_fee.get()
    }

    pub(crate) fn refusal_metadata<'a>(
        &self,
        event: &'a crate::kiro::model::events::Event,
    ) -> Option<std::borrow::Cow<'a, crate::kiro::model::events::MetadataEvent>> {
        event.refusal_metadata_with_markers(
            self.pool_screening()
                .map(|p| {
                    p.config
                        .session_protection
                        .upstream_error_markers
                        .as_slice()
                })
                .or_else(|| {
                    self.protection()
                        .map(|p| p.config.upstream_error_markers.as_slice())
                })
                .unwrap_or_default(),
        )
    }

    pub(crate) fn set_risk_error(&self, error: super::risk_error::RiskError) {
        let _ = self.risk_error.set(error);
    }

    pub(crate) fn risk_error(&self) -> Option<&super::risk_error::RiskError> {
        if self
            .pool_screening()
            .is_some_and(|p| p.target().is_some() && p.pending().is_none())
        {
            return None;
        }
        self.risk_error.get()
    }

    pub(crate) fn policy_error_detail(&self) -> String {
        self.risk_error()
            .map(|error| error.detail())
            .unwrap_or_else(|| "upstream_refusal_policy_blocked".into())
    }

    pub(crate) fn policy_error_response(&self, request_id: &str) -> axum::response::Response {
        if let Some(control) = self.pool_control() {
            return control.response(request_id);
        }
        if let Some(error) = self.risk_error() {
            return error.response(axum::http::StatusCode::FORBIDDEN, request_id);
        }
        super::envelope::error_response_with_id(
            axum::http::StatusCode::FORBIDDEN,
            "permission_error",
            "Request stopped by the configured upstream refusal protection policy.",
            request_id,
        )
    }

    pub(crate) fn stop_for_policy(&self) {
        self.policy_stopped.store(true, Ordering::Release);
    }

    pub(crate) fn policy_stopped(&self) -> bool {
        self.policy_stopped.load(Ordering::Acquire)
    }

    pub(crate) fn set_screening_metadata(&self, metadata: serde_json::Value) {
        let _ = self.screening_metadata.set(metadata);
    }

    pub(crate) fn has_thinking_policy_metadata(&self) -> bool {
        self.thinking_policy_metadata.get().is_some()
    }

    pub(crate) fn set_thinking_policy_metadata(&self, metadata: serde_json::Value) {
        let _ = self.thinking_policy_metadata.set(metadata);
    }

    pub(crate) fn merge_screening_metadata(
        &self,
        metadata: Option<serde_json::Value>,
    ) -> Option<serde_json::Value> {
        if self.screening_metadata.get().is_none()
            && self.thinking_policy_metadata.get().is_none()
            && self.pool_screening().and_then(|p| p.metadata()).is_none()
        {
            return metadata;
        }
        let mut metadata = metadata
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        if let Some(screening) = self.screening_metadata.get() {
            metadata["requestScreening"] = screening.clone();
        }
        if let Some(policy) = self.pool_screening().and_then(|p| p.metadata()) {
            metadata["poolScreening"] = policy;
        }
        if let Some(thinking) = self.thinking_policy_metadata.get() {
            metadata["thinkingPolicy"] = thinking.clone();
        }
        Some(metadata)
    }

    pub(crate) fn attribution(&self) -> Arc<crate::kiro::call_trace::McpCallAttributionSink> {
        self.attribution.clone()
    }

    pub(crate) fn record_credential_dispatch_elapsed(&self, elapsed: Duration) {
        saturating_add_ms(&self.credential_dispatch_elapsed_ms, elapsed);
    }

    pub(crate) fn record_upstream_header_wait(&self, elapsed: Duration) {
        saturating_add_ms(&self.upstream_header_wait_ms, elapsed);
    }

    pub(crate) fn credential_dispatch_elapsed_ms(&self) -> Option<u64> {
        nonzero_ms(&self.credential_dispatch_elapsed_ms)
    }

    pub(crate) fn upstream_header_wait_ms(&self) -> Option<u64> {
        nonzero_ms(&self.upstream_header_wait_ms)
    }

    pub(crate) fn max_attempts(&self) -> u32 {
        self.max_attempts.load(Ordering::Acquire)
    }

    /// 狂暴模式抬高请求级发送上限到 `账号数 × 端点数 × 轮数`。
    ///
    /// 常规上限硬 clamp 在 `1..=32`，而狂暴模式的整个意义就是把所有账号在所有
    /// 端点上轮一遍：20 个账号根本轮不完就会被这个上限静默截断。这里只放宽计数
    /// 上限，`reserve` 仍然逐次预留，「下游已提交后立即停止」的保护不受影响。
    ///
    /// 只升不降：并发的 fallback 路径不会因为本次抬高而丢失既有额度。
    pub(crate) fn raise_max_attempts_for_berserk(&self, required: u32) {
        self.raise_max_attempts(required);
    }

    /// 抬高请求级发送上限（只升不降），用于一个请求内需要多次上游调用的流程。
    pub(crate) fn raise_max_attempts(&self, required: u32) {
        // 消耗计数与「下游已提交」共用一个 u32，计数只占低 31 位，
        // 上限必须留在 CONSUMED_MASK 之内，否则计数会溢出踩到标志位。
        self.max_attempts
            .fetch_max(required.min(CONSUMED_MASK), Ordering::AcqRel);
    }

    /// The request start is shared by local and external routing phases.  A
    /// fallback route must not receive a fresh queue budget merely because it
    /// was entered later in the request lifecycle.
    pub(crate) fn started_at(&self) -> Instant {
        self.started_at
    }

    /// Installs the request-wide dispatch deadline once at admission time.
    /// Tests that construct a budget directly intentionally leave it unset and
    /// retain the legacy per-stage wait behavior.
    pub(crate) fn set_dispatch_deadline_after(&self, duration: Duration) {
        let _ = self
            .dispatch_deadline
            .set(self.started_at + duration.max(Duration::from_millis(1)));
    }

    /// Installs the request route once; later calls keep the first value.
    pub(crate) fn set_dispatch_route(&self, route: &str) {
        let _ = self.dispatch_route.set(route.to_string());
    }

    pub(crate) fn dispatch_route(&self) -> Option<&str> {
        self.dispatch_route.get().map(String::as_str)
    }

    /// 记录在本请求内空回（或输出了无法修复的工具参数）的本地账号：后续换号不再选它，
    /// 但不冷却，不影响其他请求。
    pub(crate) fn exclude_empty_turn_credential(&self, credential_id: u64) {
        self.empty_turn_credential_ids.lock().insert(credential_id);
    }

    /// Local credentials later dispatches of this request should skip.
    pub(crate) fn empty_turn_credential_ids(&self) -> HashSet<u64> {
        self.empty_turn_credential_ids.lock().clone()
    }

    pub(crate) fn configure_local_retry_handoff(
        &self,
        failures: u32,
        readiness: RetryHandoffReadiness,
    ) {
        *self.local_retry_handoff.lock() = (failures > 0).then_some(LocalRetryHandoffPolicy {
            failures,
            readiness,
        });
    }

    #[cfg(test)]
    pub(crate) fn set_local_retry_handoff_after_failures(&self, failures: u32) {
        self.configure_local_retry_handoff(failures, Arc::new(|| Box::pin(async { true })));
    }

    pub(crate) fn local_retry_handoff_after_failures(&self) -> u32 {
        if !self.permits_pool(super::pool_screening::PoolSide::External) {
            return 0;
        }
        self.local_retry_handoff
            .lock()
            .as_ref()
            .map_or(0, |policy| policy.failures)
    }

    pub(crate) async fn local_retry_handoff_ready(&self) -> bool {
        if !self.permits_pool(super::pool_screening::PoolSide::External) {
            return false;
        }
        let readiness = self
            .local_retry_handoff
            .lock()
            .as_ref()
            .map(|policy| policy.readiness.clone());
        match readiness {
            Some(readiness) => readiness().await,
            None => false,
        }
    }

    pub(crate) fn dispatch_deadline(&self) -> Option<Instant> {
        let deadline = *self.dispatch_deadline.get()?;
        // Only exclude moderation that overlapped this budget. Later summary
        // calls share the decision but have their own dispatch start time.
        // Request and first-output deadlines remain absolute.
        let moderation = self
            .pool_screening()
            .map(|policy| policy.moderation_elapsed_since(self.started_at));
        Some(deadline + moderation.unwrap_or_default())
    }

    pub(crate) fn dispatch_remaining(&self) -> Option<Duration> {
        self.dispatch_deadline()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn auxiliary_budget(&self) -> Arc<AuxiliaryAttemptBudget> {
        self.auxiliary.clone()
    }

    pub(crate) fn auxiliary_snapshot(&self) -> AuxiliaryAttemptSnapshot {
        self.auxiliary.snapshot()
    }

    /// Reserves one real inference HTTP send. `preserve_attempts` is a routing
    /// policy limit, used to keep capacity for a later channel without
    /// pre-consuming a synthetic attempt.
    pub(crate) fn reserve(
        &self,
        kind: InferenceAttemptKind,
        preserve_attempts: u32,
    ) -> Result<u32, InferenceAttemptRejection> {
        if self.slot_sent.load(Ordering::Acquire) {
            return Err(InferenceAttemptRejection::Exhausted);
        }
        if self.policy_stopped()
            || !self.permits_pool(match kind {
                InferenceAttemptKind::ExternalPool => super::pool_screening::PoolSide::External,
                _ => super::pool_screening::PoolSide::Local,
            })
        {
            return Err(InferenceAttemptRejection::PolicyBlocked);
        }
        if self.external_only.load(Ordering::Acquire) && kind != InferenceAttemptKind::ExternalPool
        {
            return Err(InferenceAttemptRejection::ReservedForFallback);
        }
        let max_attempts = self.max_attempts();
        let effective_limit =
            max_attempts.saturating_sub(preserve_attempts.min(max_attempts.saturating_sub(1)));
        let next = self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                if state & DOWNSTREAM_COMMITTED_BIT != 0 {
                    return None;
                }
                let consumed = state & CONSUMED_MASK;
                (consumed < effective_limit).then_some(consumed + 1)
            })
            .map(|previous| (previous & CONSUMED_MASK) + 1)
            .map_err(|state| {
                if state & DOWNSTREAM_COMMITTED_BIT != 0 {
                    InferenceAttemptRejection::DownstreamCommitted
                } else if state & CONSUMED_MASK < max_attempts {
                    InferenceAttemptRejection::ReservedForFallback
                } else {
                    self.exhausted.store(true, Ordering::Release);
                    InferenceAttemptRejection::Exhausted
                }
            })?;

        // A replacement attempt now owns a real inference-send reservation.
        // Queue/selection/refresh failures before this point must retain the
        // deferred source bill; a dispatched target settles its own usage.
        self.reschedule_started.store(false, Ordering::Release);

        if next > 1
            && let Some(fee) = self.handling_fee()
        {
            // A newly reserved physical attempt owns fee eligibility in every
            // routing mode. Historical evidence cannot authorize its refusal.
            fee.begin_new_attempt();
        }
        match kind {
            InferenceAttemptKind::LocalCredential => {
                self.local_attempts.fetch_add(1, Ordering::Relaxed);
            }
            InferenceAttemptKind::ExternalPool => {
                self.external_attempts.fetch_add(1, Ordering::Relaxed);
            }
            InferenceAttemptKind::Mcp => {
                self.mcp_attempts.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(next)
    }

    pub(crate) fn mark_downstream_committed(&self) {
        self.state
            .fetch_or(DOWNSTREAM_COMMITTED_BIT, Ordering::AcqRel);
        if let Some(policy) = self.pool_screening() {
            policy.public_committed.store(true, Ordering::Release);
        }
    }

    pub(crate) fn available_attempts(&self, preserve_attempts: u32) -> u32 {
        if self.policy_stopped() || self.slot_sent.load(Ordering::Acquire) {
            return 0;
        }
        let state = self.state.load(Ordering::Acquire);
        if state & DOWNSTREAM_COMMITTED_BIT != 0 {
            return 0;
        }
        let consumed = state & CONSUMED_MASK;
        self.max_attempts()
            .saturating_sub(preserve_attempts.min(self.max_attempts().saturating_sub(1)))
            .saturating_sub(consumed)
    }

    pub(crate) fn snapshot(&self) -> InferenceAttemptSnapshot {
        let state = self.state.load(Ordering::Acquire);
        let consumed = state & CONSUMED_MASK;
        InferenceAttemptSnapshot {
            max_attempts: self.max_attempts(),
            consumed,
            local_attempts: self.local_attempts.load(Ordering::Acquire),
            external_attempts: self.external_attempts.load(Ordering::Acquire),
            mcp_attempts: self.mcp_attempts.load(Ordering::Acquire),
            exhausted: consumed >= self.max_attempts() || self.exhausted.load(Ordering::Acquire),
            downstream_committed: state & DOWNSTREAM_COMMITTED_BIT != 0,
        }
    }
}

fn saturating_add_ms(target: &AtomicU64, elapsed: Duration) {
    let millis = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
    let _ = target.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
        Some(current.saturating_add(millis))
    });
}

impl Drop for InferenceAttemptBudget {
    fn drop(&mut self) {
        // Cancellation between the external final error and the local usage
        // guard must retain one business record. After target dispatch starts,
        // its existing cancellation guard owns this instead.
        if !self.has_final_usage()
            && let Some(mut pending) = self.deferred_usage.get_mut().take()
        {
            pending.record.status = super::usage::UsageRecordStatus::ClientDropped;
            pending.record.error_type = Some("client_disconnected".into());
            pending.record.error_message =
                Some("Client disconnected before fallback dispatch".into());
            pending.record.error_detail = pending.record.error_message.clone();
            pending.record.error_source = Some("downstream_client".into());
            pending.record.error_status_code = None;
            pending.record.raw_upstream_error = None;
            pending.record.public_error_status_code = None;
            pending.record.public_error_type = None;
            pending.record.public_error_message = None;
            if let Some(trace) = pending.record.latency_trace.as_mut() {
                trace.inference_attempts = Some(self.snapshot());
            }
            pending.record.error_metadata =
                self.merge_screening_metadata(pending.record.error_metadata.take());
            pending.recorder.record(*pending.record);
        }
    }
}

fn nonzero_ms(target: &AtomicU64) -> Option<u64> {
    let value = target.load(Ordering::Acquire);
    (value > 0).then_some(value)
}

#[cfg(test)]
mod tests {
    // This is a candidate snippet only, applied by the parent after the current
    // running targeted source snapshot has completed. It tests the consumed-
    // send boundary rather than exposing or asserting a new private field.
    fn deferred_source_watermark_fixture(
        max_attempts: u32,
    ) -> (
        InferenceAttemptBudget,
        Arc<super::super::usage::UsageRecorder>,
    ) {
        use crate::anthropic::pool_screening::RequestPoolScreening;
        use crate::model::request_screening::{GlobalScreeningPolicy, RequestScreeningConfig};
        let budget = InferenceAttemptBudget::new(max_attempts);
        let policy = RequestPoolScreening::new(
            RequestScreeningConfig {
                global_policy: Some(GlobalScreeningPolicy::default()),
                ..Default::default()
            },
            bytes::Bytes::from_static(b"{}"),
            Default::default(),
            "/v1/messages".into(),
            None,
            budget.request_id().into(),
            true,
            true,
        );
        budget.set_pool_screening(policy);
        assert_eq!(budget.reserve(InferenceAttemptKind::ExternalPool, 0), Ok(1));
        let recorder = Arc::new(super::super::usage::UsageRecorder::new(10));
        let mut source =
            super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                budget.request_id(),
                "/source/v1/messages",
                None,
                "source_fixture",
                "external_dispatch",
                http::StatusCode::TOO_MANY_REQUESTS,
                1,
                None,
                None,
            );
        source.model = "claude-sonnet-4-6".into();
        source.external_pool_id = Some(30);
        source.route_kind = Some(super::super::usage::UsageRouteKind::ExternalPool);
        source.usage_source = super::super::usage::UsageSource::UpstreamMetadata;
        source.raw_usage = Some(super::super::usage::ExternalPoolUsageSnapshot {
            total_input_tokens: 1750,
            input_tokens: 1000,
            billable_input_tokens: 1500,
            output_tokens: 900,
            cache_read_input_tokens: 250,
            cache_creation_input_tokens: 500,
            cache_creation_5m_input_tokens: 400,
            cache_creation_1h_input_tokens: 100,
        });
        source.compat_input_tokens = 1000;
        source.output_tokens = 900;
        source.cache_read_input_tokens = 250;
        source.cache_creation_input_tokens = 500;
        source.cache_creation_5m_input_tokens = 400;
        source.cache_creation_1h_input_tokens = 100;
        source.estimated_cost_usd = 0.25;
        source.original_cost_usd = 0.25;
        budget.defer_usage(recorder.clone(), source);
        budget.begin_retry_dispatch();
        assert!(budget.needs_pre_usage_terminal_projection());
        (budget, recorder)
    }

    fn assert_rejected_target_retains_deferred_source(
        budget: &InferenceAttemptBudget,
        recorder: &super::super::usage::UsageRecorder,
    ) {
        assert_eq!(budget.snapshot().consumed, 1);
        assert!(budget.needs_pre_usage_terminal_projection());
        budget.project_pre_usage_terminal(
            429,
            Some("rate_limit_error"),
            Some("target not sent"),
            &super::super::pricing::PricingCatalog::default(),
        );
        budget.finish_deferred_usage(false);
        let rows = recorder
            .query(super::super::usage::UsageRecordQuery::default())
            .records;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.output_tokens, 900);
        assert_eq!(row.compat_input_tokens, 1000);
        assert_eq!(row.cache_read_input_tokens, 250);
        assert_eq!(row.cache_creation_5m_input_tokens, 400);
        assert_eq!(row.cache_creation_1h_input_tokens, 100);
        assert_eq!(row.original_cost_usd, 0.25);
        assert_eq!(row.error_source.as_deref(), Some("local_pre_dispatch"));
        let provenance = &row.error_metadata.as_ref().unwrap()["preDispatchBilling"];
        assert_eq!(provenance["sourceExternalPoolId"], 30);
        assert_eq!(provenance["sourceBaseOutputTokens"], 900);
        assert_eq!(provenance["targetUpstreamSent"], false);
    }

    #[test]
    fn pre_usage_defer_watermark_policy_blocked_reserve_retains_source() {
        let (budget, recorder) = deferred_source_watermark_fixture(4);
        budget.stop_for_policy();
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 0),
            Err(InferenceAttemptRejection::PolicyBlocked)
        );
        assert_rejected_target_retains_deferred_source(&budget, &recorder);
    }

    #[test]
    fn pre_usage_defer_watermark_reserved_fallback_reserve_retains_source() {
        let (budget, recorder) = deferred_source_watermark_fixture(2);
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 1),
            Err(InferenceAttemptRejection::ReservedForFallback)
        );
        assert_rejected_target_retains_deferred_source(&budget, &recorder);
    }

    #[test]
    fn pre_usage_defer_watermark_exhausted_reserve_retains_source() {
        let (budget, recorder) = deferred_source_watermark_fixture(1);
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 0),
            Err(InferenceAttemptRejection::Exhausted)
        );
        assert_rejected_target_retains_deferred_source(&budget, &recorder);
    }

    #[test]
    fn pre_usage_defer_watermark_downstream_committed_reserve_retains_source() {
        let (budget, recorder) = deferred_source_watermark_fixture(4);
        budget.mark_downstream_committed();
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 0),
            Err(InferenceAttemptRejection::DownstreamCommitted)
        );
        assert_rejected_target_retains_deferred_source(&budget, &recorder);
    }

    #[test]
    fn pre_usage_defer_watermark_real_target_send_then_retry_does_not_revive_old_source() {
        for kind in [
            InferenceAttemptKind::LocalCredential,
            InferenceAttemptKind::ExternalPool,
        ] {
            for status in [
                super::super::usage::UsageRecordStatus::Success,
                super::super::usage::UsageRecordStatus::Error,
                super::super::usage::UsageRecordStatus::ClientDropped,
            ] {
                let (budget, recorder) = deferred_source_watermark_fixture(2);
                assert_eq!(budget.reserve(kind, 0), Ok(2));
                assert!(!budget.needs_pre_usage_terminal_projection());
                // Actual provider loops reenter begin_retry_dispatch before
                // capacity/refresh/selection, even after this target has sent.
                budget.begin_retry_dispatch();
                assert_eq!(
                    budget.reserve(kind, 0),
                    Err(InferenceAttemptRejection::Exhausted)
                );
                assert!(
                    !budget.needs_pre_usage_terminal_projection(),
                    "a later zero-send retry cannot resurrect the older external bill"
                );
                let mut target = super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                        budget.request_id(), "/target/v1/messages", None, "target_fixture", "local_account",
                        http::StatusCode::BAD_GATEWAY, 1, None, None,
                    );
                target.status = status;
                target.output_tokens = 7;
                target.compat_input_tokens = 11;
                target.original_cost_usd = 0.005;
                target.estimated_cost_usd = 0.006;
                assert!(budget.claim_final_usage());
                recorder.record(target);
                budget.finish_deferred_usage(false);
                drop(budget);
                let rows = recorder
                    .query(super::super::usage::UsageRecordQuery::default())
                    .records;
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].status, status);
                assert_eq!(rows[0].output_tokens, 7);
                assert_eq!(rows[0].compat_input_tokens, 11);
                assert_eq!(rows[0].original_cost_usd, 0.005);
                assert!(
                    rows[0]
                        .error_metadata
                        .as_ref()
                        .and_then(|v| v.get("preDispatchBilling"))
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn pre_usage_defer_watermark_repeated_zero_send_projection_keeps_source_anchor() {
        let (budget, recorder) = deferred_source_watermark_fixture(2);
        for _ in 0..2 {
            let target =
                super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                    budget.request_id(),
                    "/target/v1/messages",
                    None,
                    "target_fixture",
                    "local_account",
                    http::StatusCode::TOO_MANY_REQUESTS,
                    1,
                    None,
                    None,
                );
            budget.defer_pre_usage_rejection(recorder.clone(), target);
            assert!(budget.needs_pre_usage_terminal_projection());
        }
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 0),
            Ok(2)
        );
        budget.begin_retry_dispatch();
        assert!(!budget.needs_pre_usage_terminal_projection());
        // Target cancellation after a real reservation belongs to the target's
        // existing cancellation owner; do not emit the stale source on Drop.
        assert!(budget.claim_final_usage());
        drop(budget);
        assert!(
            recorder
                .query(super::super::usage::UsageRecordQuery::default())
                .records
                .is_empty()
        );

        // A later real source may legitimately replace the earlier deferred bill.
        // Its fresh watermark must again allow a genuinely zero-send target.
        let (budget, recorder) = deferred_source_watermark_fixture(4);
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 0),
            Ok(2)
        );
        assert_eq!(budget.reserve(InferenceAttemptKind::ExternalPool, 0), Ok(3));
        let mut latest =
            super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                budget.request_id(),
                "/latest-source/v1/messages",
                None,
                "latest_source",
                "external_dispatch",
                http::StatusCode::TOO_MANY_REQUESTS,
                1,
                None,
                None,
            );
        latest.model = "claude-sonnet-4-6".into();
        latest.external_pool_id = Some(44);
        latest.route_kind = Some(super::super::usage::UsageRouteKind::ExternalPool);
        latest.output_tokens = 77;
        latest.original_cost_usd = 0.08;
        latest.estimated_cost_usd = 0.08;
        budget.defer_usage(recorder.clone(), latest);
        budget.begin_retry_dispatch();
        assert!(budget.needs_pre_usage_terminal_projection());
        budget.project_pre_usage_terminal(
            429,
            Some("rate_limit_error"),
            Some("latest target not sent"),
            &super::super::pricing::PricingCatalog::default(),
        );
        budget.finish_deferred_usage(false);
        let rows = recorder
            .query(super::super::usage::UsageRecordQuery::default())
            .records;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].output_tokens, 77);
        assert_eq!(rows[0].original_cost_usd, 0.08);
        let source = &rows[0].error_metadata.as_ref().unwrap()["preDispatchBilling"];
        assert_eq!(source["sourceExternalPoolId"], 44);
        assert_eq!(source["sourceBaseOutputTokens"], 77);
    }

    #[test]
    fn pre_usage_rejection_retains_complete_source_bill_before_idempotent_projection() {
        use super::super::usage::{ExternalPoolUsageSnapshot, UsageRouteKind, UsageSource};
        use super::*;
        use crate::model::request_screening::{UpstreamHandlingFeeConfig, UpstreamHandlingFeeMode};

        for external_source in [false, true] {
            let recorder = Arc::new(super::super::usage::UsageRecorder::new(10));
            let budget = InferenceAttemptBudget::new(4);
            let fee = Arc::new(super::super::handling_fee::HandlingFeeState::new(
                UpstreamHandlingFeeConfig {
                    enabled: true,
                    mode: UpstreamHandlingFeeMode::OutputTokens,
                    output_tokens: 1234,
                    ..Default::default()
                },
                vec!["CYBER".into()],
            ));
            let metadata = serde_json::from_value(serde_json::json!({
                "stopReason":"CONTENT_FILTERED", "stopDetails":{"refusal":{"category":"CYBER"}}
            }))
            .unwrap();
            assert!(fee.observe_trusted(&metadata));
            let pricing = super::super::pricing::PricingCatalog::default();
            let charge = fee
                .charge(&pricing, "claude-sonnet-4-6", 900)
                .unwrap()
                .unwrap();
            let fee_cost =
                f64::from(charge.added_output_tokens) * charge.output_cost_per_token.unwrap();
            budget.set_handling_fee(fee);
            let make_record = |endpoint, reason, status| {
                super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                    budget.request_id(), endpoint, None, reason, "fixture", status, 1, None, None,
                )
            };
            let mut source = make_record(
                "/source/v1/messages",
                "source_refusal",
                http::StatusCode::FORBIDDEN,
            );
            source.model = "claude-sonnet-4-6".into();
            source.upstream_model = Some("claude-sonnet-4-6".into());
            source.credential_id = (!external_source).then_some(42);
            source.credential_label = (!external_source).then_some("source-local".into());
            source.external_pool_id = external_source.then_some(30);
            source.external_pool_name = external_source.then_some("source-external".into());
            source.route_kind = Some(if external_source {
                UsageRouteKind::ExternalPool
            } else {
                UsageRouteKind::LocalCredential
            });
            let raw = ExternalPoolUsageSnapshot {
                total_input_tokens: 1750,
                input_tokens: 1000,
                billable_input_tokens: 1500,
                output_tokens: 900,
                cache_read_input_tokens: 250,
                cache_creation_input_tokens: 500,
                cache_creation_5m_input_tokens: 400,
                cache_creation_1h_input_tokens: 100,
            };
            source.usage_source = UsageSource::UpstreamMetadata;
            source.raw_usage = Some(raw);
            source.total_input_tokens = 1750;
            source.compat_input_tokens = 1000;
            source.billable_input_tokens = 1500;
            source.output_tokens = 2134;
            source.cache_read_input_tokens = 250;
            source.cache_creation_input_tokens = 500;
            source.cache_creation_5m_input_tokens = 400;
            source.cache_creation_1h_input_tokens = 100;
            source.estimated_cost_usd = 0.25 + fee_cost;
            source.original_cost_usd = 0.25;
            source.kiro_metering_usage = 0.42;
            source.pricing_available = true;
            source.pricing_model = Some("claude-sonnet-4-6".into());
            source.error_metadata = Some(serde_json::json!({
                "upstreamTokenSurcharge":charge.audit_json(), "sourceOnly":true,
            }));
            if external_source {
                source.external_pool_billing = Some(
                    serde_json::from_value(serde_json::json!({
                        "rawUsage":raw, "reportedUsage":raw, "rawCostUsd":0.25,
                        "pricingAvailable":true, "usageProjectionMode":"passthrough",
                    }))
                    .unwrap(),
                );
            }
            budget.defer_usage(recorder.clone(), source);

            let mut target = make_record(
                "/target/v1/messages",
                "target_validation",
                http::StatusCode::BAD_REQUEST,
            );
            target.error_message = Some("target validation failed".into());
            target.error_metadata = Some(serde_json::json!({"targetOnly":true}));
            budget.defer_pre_usage_rejection(recorder.clone(), target);
            for _ in 0..2 {
                budget.project_pre_usage_terminal(
                    400,
                    Some("invalid_request_error"),
                    Some("target validation failed"),
                    &pricing,
                );
            }
            budget.finish_deferred_usage(false);
            let rows = recorder
                .query(super::super::usage::UsageRecordQuery::default())
                .records;
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row.endpoint, "/target/v1/messages");
            assert_eq!(row.public_error_status_code, Some(400));
            assert_eq!(
                row.public_error_message.as_deref(),
                Some("target validation failed")
            );
            assert_eq!(row.error_type.as_deref(), Some("invalid_request_error"));
            assert_eq!(row.error_source.as_deref(), Some("local_pre_dispatch"));
            assert!(row.raw_upstream_error.is_none());
            assert_eq!(row.model, "claude-sonnet-4-6");
            assert_eq!(row.raw_usage, Some(raw));
            assert_eq!(row.usage_source, UsageSource::UpstreamMetadata);
            assert_eq!(row.total_input_tokens, 1750);
            assert_eq!(row.compat_input_tokens, 1000);
            assert_eq!(row.billable_input_tokens, 1500);
            assert_eq!(row.cache_read_input_tokens, 250);
            assert_eq!(row.cache_creation_input_tokens, 500);
            assert_eq!(row.cache_creation_5m_input_tokens, 400);
            assert_eq!(row.cache_creation_1h_input_tokens, 100);
            assert_eq!(row.output_tokens, 900);
            assert!((row.estimated_cost_usd - 0.25).abs() < 1e-12);
            assert_eq!(row.original_cost_usd, 0.25);
            assert_eq!(row.kiro_metering_usage, 0.42);
            assert_eq!(row.external_pool_billing.is_some(), external_source);
            if let Some(billing) = &row.external_pool_billing {
                assert_eq!(billing.raw_usage, raw);
                assert_eq!(billing.raw_cost_usd, 0.25);
            }
            let metadata = row.error_metadata.as_ref().unwrap();
            assert!(metadata.get("upstreamTokenSurcharge").is_none());
            assert_eq!(metadata["sourceOnly"], true);
            assert_eq!(metadata["targetOnly"], true);
            let provenance = &metadata["preDispatchBilling"];
            assert_eq!(provenance["billingOwner"], "prior_attempt");
            assert_eq!(provenance["targetUpstreamSent"], false);
            assert_eq!(provenance["sourceBaseOutputTokens"], 900);
            assert!((provenance["sourceBaseCostUsd"].as_f64().unwrap() - 0.25).abs() < 1e-12);
            assert_eq!(
                provenance["sourceRawUsage"],
                serde_json::to_value(raw).unwrap()
            );
            if external_source {
                assert_eq!(provenance["sourceExternalPoolId"], 30);
                assert_eq!(provenance["sourceRouteKind"], "external_pool");
            } else {
                assert_eq!(provenance["sourceCredentialId"], 42);
                assert_eq!(provenance["sourceRouteKind"], "local_credential");
            }
        }
    }

    #[test]
    fn zero_send_technical_terminal_retains_prior_consumption_without_source_surcharge() {
        use super::*;
        use crate::model::request_screening::{UpstreamHandlingFeeConfig, UpstreamHandlingFeeMode};
        let recorder = Arc::new(super::super::usage::UsageRecorder::new(10));
        let budget = InferenceAttemptBudget::new(4);
        let fee = Arc::new(super::super::handling_fee::HandlingFeeState::new(
            UpstreamHandlingFeeConfig {
                enabled: true,
                mode: UpstreamHandlingFeeMode::OutputTokens,
                output_tokens: 1234,
                ..Default::default()
            },
            vec!["CYBER".into()],
        ));
        let metadata = serde_json::from_value(serde_json::json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER"}}})).unwrap();
        assert!(fee.observe_trusted(&metadata));
        let pricing = super::super::pricing::PricingCatalog::default();
        let charge = fee
            .charge(&pricing, "claude-sonnet-4-6", 900)
            .unwrap()
            .unwrap();
        budget.set_handling_fee(fee);
        let mut source =
            super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                budget.request_id(),
                "/v1/messages",
                None,
                "source_fixture",
                "external_dispatch",
                http::StatusCode::FORBIDDEN,
                1,
                None,
                None,
            );
        source.model = "claude-sonnet-4-6".into();
        source.credential_id = Some(42);
        source.compat_input_tokens = 1000;
        source.cache_creation_input_tokens = 500;
        source.cache_creation_5m_input_tokens = 500;
        source.cache_read_input_tokens = 250;
        source.billable_input_tokens = 1500;
        source.output_tokens = 2134;
        let fee_cost =
            f64::from(charge.added_output_tokens) * charge.output_cost_per_token.unwrap();
        source.estimated_cost_usd = 0.25 + fee_cost;
        source.original_cost_usd = 0.25;
        source.error_metadata =
            Some(serde_json::json!({"upstreamTokenSurcharge":charge.audit_json()}));
        budget.defer_usage(recorder.clone(), source);
        budget.project_pre_usage_terminal(
            429,
            Some("rate_limit_error"),
            Some("queue full"),
            &pricing,
        );
        budget.project_pre_usage_terminal(
            429,
            Some("rate_limit_error"),
            Some("queue full"),
            &pricing,
        );
        budget.finish_deferred_usage(false);
        let rows = recorder
            .query(super::super::usage::UsageRecordQuery::default())
            .records;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.compat_input_tokens, 1000);
        assert_eq!(row.cache_creation_input_tokens, 500);
        assert_eq!(row.cache_read_input_tokens, 250);
        assert_eq!(row.output_tokens, 900);
        assert!((row.estimated_cost_usd - 0.25).abs() < 1e-12);
        assert_eq!(row.original_cost_usd, 0.25);
        assert!(
            row.error_metadata
                .as_ref()
                .unwrap()
                .get("upstreamTokenSurcharge")
                .is_none()
        );
        let provenance = &row.error_metadata.as_ref().unwrap()["preDispatchBilling"];
        assert_eq!(provenance["billingOwner"], "prior_attempt");
        assert_eq!(provenance["sourceCredentialId"], 42);
        assert_eq!(provenance["targetUpstreamSent"], false);
    }

    #[test]
    fn global_pool_screening_deferred_source_cancellation_has_client_terminal_and_keeps_fee() {
        use super::*;
        let recorder = Arc::new(super::super::usage::UsageRecorder::new(10));
        let budget = InferenceAttemptBudget::new(4);
        let mut source =
            super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                budget.request_id(),
                "/v1/messages",
                None,
                "source_fixture",
                "external_dispatch",
                http::StatusCode::TOO_MANY_REQUESTS,
                1,
                None,
                None,
            );
        source.output_tokens = 1234;
        source.error_source = Some("external_account".into());
        source.public_error_status_code = Some(429);
        source.public_error_type = Some("rate_limit_error".into());
        source.public_error_message = Some("source fixture".into());
        budget.defer_usage(recorder.clone(), source);
        drop(budget);
        let records = recorder
            .query(super::super::usage::UsageRecordQuery::default())
            .records;
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].status,
            super::super::usage::UsageRecordStatus::ClientDropped
        );
        assert_eq!(records[0].output_tokens, 1234);
        assert_eq!(
            records[0].error_source.as_deref(),
            Some("downstream_client")
        );
        assert_eq!(records[0].error_status_code, None);
        assert_eq!(records[0].public_error_status_code, None);
        assert_eq!(records[0].public_error_type, None);
    }

    fn fee_attempt_budget_fixture(
        max_attempts: u32,
        explicit: bool,
    ) -> (
        InferenceAttemptBudget,
        Arc<super::super::handling_fee::HandlingFeeState>,
    ) {
        use crate::model::request_screening::{
            GlobalScreeningPolicy, RequestScreeningConfig, UpstreamHandlingFeeConfig,
            UpstreamHandlingFeeMode,
        };
        let budget = InferenceAttemptBudget::new(max_attempts);
        if explicit {
            budget.set_pool_screening(super::super::pool_screening::RequestPoolScreening::new(
                RequestScreeningConfig {
                    global_policy: Some(GlobalScreeningPolicy::default()),
                    ..Default::default()
                },
                bytes::Bytes::from_static(b"{}"),
                Default::default(),
                "/v1/messages".into(),
                None,
                budget.request_id().into(),
                true,
                true,
            ));
        }
        let fee = Arc::new(super::super::handling_fee::HandlingFeeState::new(
            UpstreamHandlingFeeConfig {
                enabled: true,
                mode: UpstreamHandlingFeeMode::OutputTokens,
                output_tokens: 1234,
                ..Default::default()
            },
            vec!["CYBER".into()],
        ));
        budget.set_handling_fee(fee.clone());
        (budget, fee)
    }

    fn content_fee_metadata() -> crate::kiro::model::events::MetadataEvent {
        serde_json::from_value(serde_json::json!({
            "stopReason":"CONTENT_FILTERED", "stopDetails":{"refusal":{"category":"CYBER"}},
            "tokenUsage":{"uncachedInputTokens":1000,"outputTokens":900,"cacheReadInputTokens":250,"cacheWriteInputTokens":500}
        })).unwrap()
    }

    #[test]
    fn every_pool_mode_resets_fee_on_retry_dispatch_and_each_real_target_send() {
        let pricing = super::super::pricing::PricingCatalog::default();
        for explicit in [false, true] {
            for source_kind in [
                InferenceAttemptKind::LocalCredential,
                InferenceAttemptKind::ExternalPool,
            ] {
                for target_kind in [
                    InferenceAttemptKind::LocalCredential,
                    InferenceAttemptKind::ExternalPool,
                ] {
                    for begin_dispatch in [false, true] {
                        for finalized_source in [false, true] {
                            let (budget, fee) = fee_attempt_budget_fixture(4, explicit);
                            assert_eq!(budget.reserve(source_kind, 0), Ok(1));
                            assert!(fee.observe_trusted(&content_fee_metadata()));
                            assert!(fee.chargeable());
                            assert!(fee.observed_upstream_usage().is_some());
                            if finalized_source {
                                assert_eq!(
                                    fee.charge(&pricing, "claude-sonnet-4-6", 900)
                                        .unwrap()
                                        .unwrap()
                                        .billable_output_tokens,
                                    2134
                                );
                            }
                            if begin_dispatch {
                                budget.begin_retry_dispatch();
                                assert!(
                                    !fee.chargeable(),
                                    "explicit={explicit}, source={source_kind:?}, target={target_kind:?}"
                                );
                                assert_eq!(
                                    budget.reschedule_started.load(Ordering::Acquire),
                                    explicit
                                );
                            }
                            assert_eq!(budget.reserve(target_kind, 0), Ok(2));
                            assert!(
                                !fee.chargeable(),
                                "each real target needs its own evidence; explicit={explicit}"
                            );
                            assert!(fee.terminal_public_refusal().is_none());
                            assert!(fee.observed_upstream_usage().is_none());
                            assert!(fee.finalized_charge().is_none());
                            assert_eq!(
                                fee.assessment().unwrap()["matchedMarkers"],
                                serde_json::json!(["CYBER"])
                            );
                            // A protocol stop_reason=refusal alone is not a new
                            // allowlisted upstream observation for the target.
                            let unclassified =
                                serde_json::from_value(serde_json::json!({"stopReason":"refusal"}))
                                    .unwrap();
                            assert!(!fee.observe_trusted(&unclassified));
                            assert!(
                                fee.charge(&pricing, "claude-sonnet-4-6", 7)
                                    .unwrap()
                                    .is_none()
                            );
                            assert!(fee.observe_trusted(&content_fee_metadata()));
                            let target = fee
                                .charge(&pricing, "claude-sonnet-4-6", 7)
                                .unwrap()
                                .unwrap();
                            assert_eq!(
                                (
                                    target.raw_output_tokens,
                                    target.added_output_tokens,
                                    target.billable_output_tokens
                                ),
                                (7, 1234, 1241)
                            );
                            assert_eq!(
                                fee.charge(&pricing, "claude-sonnet-4-6", 1241)
                                    .unwrap()
                                    .unwrap(),
                                target
                            );
                            assert_eq!(budget.snapshot().consumed, 2);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_pool_mode_zero_send_technical_target_keeps_real_source_usage_without_fee() {
        use super::super::usage::{
            ExternalPoolUsageSnapshot, UsageRecordStatus, UsageRouteKind, UsageSource,
        };
        let pricing = super::super::pricing::PricingCatalog::default();
        for explicit in [false, true] {
            for source_kind in [
                InferenceAttemptKind::LocalCredential,
                InferenceAttemptKind::ExternalPool,
            ] {
                for status in [401, 429, 500, 504] {
                    for finalized_source in [false, true] {
                        let (budget, fee) = fee_attempt_budget_fixture(1, explicit);
                        assert_eq!(budget.reserve(source_kind, 0), Ok(1));
                        assert!(fee.observe_trusted(&content_fee_metadata()));
                        let recorder = Arc::new(super::super::usage::UsageRecorder::new(10));
                        let mut source = super::super::usage::sampled_request_rejection_usage_record_with_metadata_and_context(
                        budget.request_id(), "/source/v1/messages", None, "source_fixture", "upstream", http::StatusCode::BAD_GATEWAY, 1, None, None);
                        source.model = "claude-sonnet-4-6".into();
                        source.credential_id =
                            (source_kind == InferenceAttemptKind::LocalCredential).then_some(42);
                        source.external_pool_id =
                            (source_kind == InferenceAttemptKind::ExternalPool).then_some(30);
                        source.route_kind =
                            Some(if source_kind == InferenceAttemptKind::ExternalPool {
                                UsageRouteKind::ExternalPool
                            } else {
                                UsageRouteKind::LocalCredential
                            });
                        source.usage_source = UsageSource::UpstreamMetadata;
                        source.compat_input_tokens = 1000;
                        source.output_tokens = 900;
                        source.billable_input_tokens = 1500;
                        source.cache_read_input_tokens = 250;
                        source.cache_creation_input_tokens = 500;
                        source.cache_creation_5m_input_tokens = 400;
                        source.cache_creation_1h_input_tokens = 100;
                        source.estimated_cost_usd = 0.25;
                        source.original_cost_usd = 0.25;
                        source.raw_usage = Some(ExternalPoolUsageSnapshot {
                            total_input_tokens: 1750,
                            input_tokens: 1000,
                            billable_input_tokens: 1500,
                            output_tokens: 900,
                            cache_read_input_tokens: 250,
                            cache_creation_input_tokens: 500,
                            cache_creation_5m_input_tokens: 400,
                            cache_creation_1h_input_tokens: 100,
                        });
                        if finalized_source {
                            let charge = fee
                                .charge(&pricing, "claude-sonnet-4-6", 900)
                                .unwrap()
                                .unwrap();
                            source.output_tokens = charge.billable_output_tokens;
                            source.estimated_cost_usd += f64::from(charge.added_output_tokens)
                                * charge.output_cost_per_token.unwrap();
                            source.error_metadata = Some(
                                serde_json::json!({"upstreamTokenSurcharge":charge.audit_json()}),
                            );
                        }
                        let raw_source = source.raw_usage;
                        budget.defer_usage(recorder.clone(), source);
                        budget.begin_retry_dispatch();
                        assert!(!fee.chargeable());
                        assert!(fee.finalized_charge().is_none());
                        assert_eq!(
                            budget.reserve(InferenceAttemptKind::ExternalPool, 0),
                            Err(InferenceAttemptRejection::Exhausted)
                        );
                        assert_eq!(budget.snapshot().consumed, 1);
                        for _ in 0..2 {
                            budget.project_pre_usage_terminal(
                                status,
                                Some("api_error"),
                                Some("target not sent"),
                                &pricing,
                            );
                        }
                        budget.finish_deferred_usage(false);
                        let rows = recorder
                            .query(super::super::usage::UsageRecordQuery::default())
                            .records;
                        assert_eq!(rows.len(), 1);
                        let row = &rows[0];
                        assert_eq!(row.status, UsageRecordStatus::Error);
                        assert_eq!(row.error_status_code, Some(status));
                        assert_eq!(row.public_error_status_code, Some(status));
                        assert_eq!(row.raw_usage, raw_source);
                        assert_eq!(
                            (
                                row.compat_input_tokens,
                                row.output_tokens,
                                row.cache_read_input_tokens,
                                row.cache_creation_input_tokens
                            ),
                            (1000, 900, 250, 500)
                        );
                        assert_eq!(
                            (
                                row.cache_creation_5m_input_tokens,
                                row.cache_creation_1h_input_tokens
                            ),
                            (400, 100)
                        );
                        assert_eq!(
                            (row.estimated_cost_usd, row.original_cost_usd),
                            (0.25, 0.25)
                        );
                        let metadata = row.error_metadata.as_ref().unwrap();
                        assert!(metadata.get("upstreamTokenSurcharge").is_none());
                        let source = &metadata["preDispatchBilling"];
                        assert_eq!(
                            source["sourceRawUsage"],
                            serde_json::to_value(raw_source.unwrap()).unwrap()
                        );
                        assert_eq!(source["sourceBaseOutputTokens"], 900);
                        assert_eq!(source["targetUpstreamSent"], false);
                        assert!(fee.finalized_charge().is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn rejected_reservation_without_dispatch_keeps_the_completed_source_fee_decision() {
        let pricing = super::super::pricing::PricingCatalog::default();
        for explicit in [false, true] {
            let (budget, fee) = fee_attempt_budget_fixture(1, explicit);
            assert_eq!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                Ok(1)
            );
            assert!(fee.observe_trusted(&content_fee_metadata()));
            let source = fee
                .charge(&pricing, "claude-sonnet-4-6", 900)
                .unwrap()
                .unwrap();
            assert_eq!(
                budget.reserve(InferenceAttemptKind::ExternalPool, 0),
                Err(InferenceAttemptRejection::Exhausted)
            );
            assert_eq!(fee.finalized_charge(), Some(source.clone()));
            assert_eq!(
                fee.charge(&pricing, "claude-sonnet-4-6", 7).unwrap(),
                Some(source)
            );
            assert_eq!(budget.snapshot().consumed, 1);
        }
    }

    #[test]
    fn configured_inference_budget_supports_thirty_two_real_sends_and_clamps_overflow() {
        use super::*;

        for (configured, expected) in [(0, 1), (1, 1), (32, 32), (33, 32), (u32::MAX, 32)] {
            let budget = InferenceAttemptBudget::new(configured);
            assert_eq!(budget.snapshot().max_attempts, expected);
            for attempt in 1..=expected {
                assert_eq!(
                    budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                    Ok(attempt)
                );
            }
            assert_eq!(
                budget.reserve(InferenceAttemptKind::ExternalPool, 0),
                Err(InferenceAttemptRejection::Exhausted)
            );
            assert_eq!(budget.snapshot().consumed, expected);
        }
    }

    #[test]
    fn first_output_deadline_survives_retries_and_downstream_ping_commitment() {
        use super::*;

        let budget = InferenceAttemptBudget::new(4);
        budget.set_first_output_deadline_after(0);
        assert!(budget.remaining_first_output_timeout().is_none());
        budget.set_first_output_deadline_after(90);
        let original = budget.first_output_deadline().unwrap();
        assert_eq!(original, budget.started_at() + Duration::from_secs(90));
        for kind in [
            InferenceAttemptKind::LocalCredential,
            InferenceAttemptKind::ExternalPool,
            InferenceAttemptKind::Mcp,
        ] {
            budget.reserve(kind, 0).unwrap();
            budget.set_first_output_deadline_after(600);
            assert_eq!(budget.first_output_deadline(), Some(original));
        }
        budget.mark_downstream_committed();
        assert_eq!(budget.first_output_deadline(), Some(original));
        assert!(budget.remaining_first_output_timeout().unwrap() <= Duration::from_secs(90));
        budget.mark_semantic_output();
        assert!(budget.remaining_first_output_timeout().is_none());
        budget.set_first_output_deadline_after(600);
        assert!(budget.first_output_deadline().is_none());
    }

    #[test]
    fn expired_first_output_deadline_is_zero_instead_of_disabled() {
        use super::*;

        let budget = InferenceAttemptBudget::new(4);
        budget
            .first_output_deadline
            .set(Instant::now() - Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            budget.remaining_first_output_timeout(),
            Some(Duration::ZERO)
        );
        budget.mark_semantic_output();
        assert_eq!(budget.remaining_first_output_timeout(), None);
    }

    #[test]
    fn refusal_policy_stops_every_route_without_consuming_synthetic_attempts() {
        use super::*;
        let budget = InferenceAttemptBudget::new(4);
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 0),
            Ok(1)
        );
        budget.stop_for_policy();
        for kind in [
            InferenceAttemptKind::LocalCredential,
            InferenceAttemptKind::ExternalPool,
            InferenceAttemptKind::Mcp,
        ] {
            assert_eq!(
                budget.reserve(kind, 0),
                Err(InferenceAttemptRejection::PolicyBlocked)
            );
        }
        budget.raise_max_attempts_for_berserk(100);
        assert_eq!(budget.available_attempts(0), 0);
        assert_eq!(budget.snapshot().consumed, 1);
    }
    use super::*;
    use std::sync::Arc;

    #[test]
    fn screening_external_only_cannot_reserve_local_or_mcp_sends() {
        let budget = InferenceAttemptBudget::new(4);
        budget.restrict_to_external();
        for kind in [
            InferenceAttemptKind::LocalCredential,
            InferenceAttemptKind::Mcp,
        ] {
            assert_eq!(
                budget.reserve(kind, 0),
                Err(InferenceAttemptRejection::ReservedForFallback)
            );
        }
        assert_eq!(budget.reserve(InferenceAttemptKind::ExternalPool, 0), Ok(1));
        budget.set_screening_metadata(serde_json::json!({"action":"external_only"}));
        let metadata = budget
            .merge_screening_metadata(Some(serde_json::json!({"diagnostic":true})))
            .unwrap();
        assert_eq!(metadata["requestScreening"]["action"], "external_only");
        assert_eq!(metadata["diagnostic"], true);
        assert_eq!(budget.snapshot().local_attempts, 0);
        assert_eq!(budget.snapshot().mcp_attempts, 0);
    }

    #[test]
    fn counts_channels_without_exceeding_limit_for_five_rounds() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(4);
            assert_eq!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                Ok(1)
            );
            assert_eq!(budget.reserve(InferenceAttemptKind::Mcp, 0), Ok(2));
            assert_eq!(budget.reserve(InferenceAttemptKind::ExternalPool, 0), Ok(3));
            assert_eq!(budget.reserve(InferenceAttemptKind::ExternalPool, 0), Ok(4));
            assert_eq!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                Err(InferenceAttemptRejection::Exhausted)
            );
            assert_eq!(
                budget.snapshot(),
                InferenceAttemptSnapshot {
                    max_attempts: 4,
                    consumed: 4,
                    local_attempts: 1,
                    mcp_attempts: 1,
                    external_attempts: 2,
                    exhausted: true,
                    downstream_committed: false,
                }
            );
        }
    }

    #[test]
    fn mcp_sends_have_a_distinct_counter_inside_the_shared_budget_for_five_rounds() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(4);
            assert_eq!(budget.reserve(InferenceAttemptKind::Mcp, 0), Ok(1));
            let snapshot = budget.snapshot();
            assert_eq!(snapshot.consumed, 1);
            assert_eq!(snapshot.local_attempts, 0);
            assert_eq!(snapshot.external_attempts, 0);
            assert_eq!(snapshot.mcp_attempts, 1);
            assert_eq!(
                snapshot.local_attempts + snapshot.external_attempts + snapshot.mcp_attempts,
                snapshot.consumed
            );
        }
    }

    #[test]
    fn policy_reservation_does_not_consume_a_synthetic_attempt() {
        let budget = InferenceAttemptBudget::new(4);
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 1),
            Ok(1)
        );
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 1),
            Ok(2)
        );
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 1),
            Ok(3)
        );
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 1),
            Err(InferenceAttemptRejection::ReservedForFallback)
        );
        assert_eq!(budget.snapshot().consumed, 3);
        assert!(!budget.snapshot().exhausted);
        assert_eq!(budget.reserve(InferenceAttemptKind::ExternalPool, 0), Ok(4));
        assert!(budget.snapshot().exhausted);
    }

    #[test]
    fn downstream_commit_rejects_all_later_sends_for_five_rounds() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(4);
            assert_eq!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                Ok(1)
            );
            budget.mark_downstream_committed();
            assert_eq!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                Err(InferenceAttemptRejection::DownstreamCommitted)
            );
            assert_eq!(
                budget.reserve(InferenceAttemptKind::ExternalPool, 0),
                Err(InferenceAttemptRejection::DownstreamCommitted)
            );
            let snapshot = budget.snapshot();
            assert_eq!(snapshot.consumed, 1);
            assert!(!snapshot.exhausted);
            assert!(snapshot.downstream_committed);
        }
    }

    #[test]
    fn concurrent_reservations_never_cross_hard_limit_for_five_rounds() {
        for max_attempts in [1, 4, 10, 32] {
            for _ in 0..5 {
                let budget = Arc::new(InferenceAttemptBudget::new(max_attempts));
                let mut threads = Vec::new();
                for index in 0..64 {
                    let budget = budget.clone();
                    threads.push(std::thread::spawn(move || {
                        let kind = match index % 3 {
                            0 => InferenceAttemptKind::LocalCredential,
                            1 => InferenceAttemptKind::ExternalPool,
                            _ => InferenceAttemptKind::Mcp,
                        };
                        budget.reserve(kind, 0).is_ok()
                    }));
                }
                let successes = threads
                    .into_iter()
                    .map(|thread| thread.join().expect("reservation thread"))
                    .filter(|reserved| *reserved)
                    .count() as u32;
                let snapshot = budget.snapshot();
                assert_eq!(successes, max_attempts);
                assert_eq!(snapshot.consumed, max_attempts);
                assert!(snapshot.exhausted);
                assert_eq!(
                    snapshot.local_attempts + snapshot.external_attempts + snapshot.mcp_attempts,
                    max_attempts
                );
            }
        }
    }

    #[test]
    fn zero_remaining_budget_is_exhausted_without_an_extra_rejected_reserve_for_five_rounds() {
        for max_attempts in [1, 4, 10] {
            for _ in 0..5 {
                let budget = InferenceAttemptBudget::new(max_attempts);
                for expected in 1..=max_attempts {
                    let kind = match expected % 3 {
                        0 => InferenceAttemptKind::Mcp,
                        1 => InferenceAttemptKind::LocalCredential,
                        _ => InferenceAttemptKind::ExternalPool,
                    };
                    assert_eq!(budget.reserve(kind, 0), Ok(expected));
                }

                assert_eq!(budget.available_attempts(0), 0);
                let snapshot = budget.snapshot();
                assert_eq!(snapshot.consumed, max_attempts);
                assert_eq!(
                    snapshot.local_attempts + snapshot.external_attempts + snapshot.mcp_attempts,
                    max_attempts
                );
                assert!(snapshot.exhausted);
                assert!(!snapshot.downstream_committed);
            }
        }
    }

    #[test]
    fn exact_concurrent_limit_is_exhausted_without_a_rejected_reservation_for_five_rounds() {
        for max_attempts in [1, 4, 10] {
            for _ in 0..5 {
                let budget = Arc::new(InferenceAttemptBudget::new(max_attempts));
                let barrier = Arc::new(std::sync::Barrier::new(max_attempts as usize));
                let threads = (0..max_attempts)
                    .map(|index| {
                        let budget = budget.clone();
                        let barrier = barrier.clone();
                        std::thread::spawn(move || {
                            barrier.wait();
                            let kind = match index % 3 {
                                0 => InferenceAttemptKind::LocalCredential,
                                1 => InferenceAttemptKind::ExternalPool,
                                _ => InferenceAttemptKind::Mcp,
                            };
                            budget.reserve(kind, 0)
                        })
                    })
                    .collect::<Vec<_>>();

                for thread in threads {
                    assert!(thread.join().expect("reservation thread").is_ok());
                }
                let snapshot = budget.snapshot();
                assert_eq!(snapshot.consumed, max_attempts);
                assert_eq!(
                    snapshot.local_attempts + snapshot.external_attempts + snapshot.mcp_attempts,
                    max_attempts
                );
                assert!(snapshot.exhausted);
            }
        }
    }

    #[test]
    fn configured_zero_clamps_to_one_and_only_exhausts_after_consumption_for_five_rounds() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(0);
            let initial = budget.snapshot();
            assert_eq!(initial.max_attempts, 1);
            assert_eq!(initial.consumed, 0);
            assert!(!initial.exhausted);

            assert_eq!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                Ok(1)
            );
            assert_eq!(budget.available_attempts(0), 0);
            assert!(budget.snapshot().exhausted);
        }
    }

    #[test]
    fn remaining_capacity_is_not_reported_as_exhausted_for_five_rounds() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(4);
            for expected in 1..=3 {
                assert_eq!(
                    budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                    Ok(expected)
                );
            }
            assert_eq!(budget.available_attempts(0), 1);
            let snapshot = budget.snapshot();
            assert_eq!(snapshot.consumed, 3);
            assert!(!snapshot.exhausted);
        }
    }

    #[test]
    fn dispatch_deadline_is_shared_and_only_installed_once() {
        let budget = InferenceAttemptBudget::new(4);
        budget.set_dispatch_deadline_after(Duration::from_secs(5));
        let first = budget
            .dispatch_deadline()
            .expect("request deadline should be installed");
        budget.set_dispatch_deadline_after(Duration::from_secs(60));
        let second = budget
            .dispatch_deadline()
            .expect("request deadline should remain available");
        assert_eq!(first, second);
        assert!(budget.dispatch_remaining().is_some());
        assert!(budget.started_at() <= first);
    }

    #[test]
    fn max_one_keeps_local_first_without_creating_a_zero_attempt_path() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(1);
            assert_eq!(budget.available_attempts(1), 1);
            assert_eq!(
                budget.reserve(InferenceAttemptKind::LocalCredential, 1),
                Ok(1)
            );
            assert_eq!(
                budget.reserve(InferenceAttemptKind::ExternalPool, 0),
                Err(InferenceAttemptRejection::Exhausted)
            );
            let snapshot = budget.snapshot();
            assert_eq!(snapshot.local_attempts, 1);
            assert_eq!(snapshot.external_attempts, 0);
            assert!(snapshot.exhausted);
        }
    }

    #[test]
    fn unavailable_fallback_does_not_reduce_local_attempts() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(4);
            assert_eq!(budget.available_attempts(0), 4);
            for expected in 1..=4 {
                assert_eq!(
                    budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                    Ok(expected)
                );
            }
            assert_eq!(budget.snapshot().local_attempts, 4);
        }
    }

    #[test]
    fn successful_local_send_does_not_touch_external_counter() {
        let budget = InferenceAttemptBudget::new(4);
        assert_eq!(
            budget.reserve(InferenceAttemptKind::LocalCredential, 1),
            Ok(1)
        );
        assert_eq!(
            budget.snapshot(),
            InferenceAttemptSnapshot {
                max_attempts: 4,
                consumed: 1,
                local_attempts: 1,
                external_attempts: 0,
                mcp_attempts: 0,
                exhausted: false,
                downstream_committed: false,
            }
        );
    }

    #[test]
    fn cancellation_after_reservation_does_not_refund_a_possible_send() {
        for _ in 0..5 {
            let budget = InferenceAttemptBudget::new(4);
            let reservation = budget.reserve(InferenceAttemptKind::LocalCredential, 0);
            assert_eq!(reservation, Ok(1));
            assert_eq!(budget.snapshot().consumed, 1);
            assert_eq!(budget.available_attempts(0), 3);
        }
    }

    #[test]
    fn auxiliary_focus_channels_are_bounded_and_do_not_touch_inference_for_five_rounds() {
        for _ in 0..5 {
            let request_budget = InferenceAttemptBudget::with_auxiliary_max_attempts(4, 2);
            let auxiliary = request_budget.auxiliary_budget();
            assert_eq!(auxiliary.reserve(AuxiliaryAttemptKind::TokenRefresh), Ok(1));
            assert_eq!(
                auxiliary.reserve(AuxiliaryAttemptKind::ProfileDiscovery),
                Ok(2)
            );
            assert_eq!(
                auxiliary.reserve(AuxiliaryAttemptKind::TokenRefresh),
                Err(AuxiliaryAttemptBudgetExhausted {
                    kind: AuxiliaryAttemptKind::TokenRefresh,
                    max_attempts: 2,
                    consumed: 2,
                })
            );
            assert_eq!(request_budget.snapshot().consumed, 0);
            assert_eq!(
                request_budget.auxiliary_snapshot(),
                AuxiliaryAttemptSnapshot {
                    max_attempts: 2,
                    consumed: 2,
                    token_refresh_attempts: 1,
                    profile_discovery_attempts: 1,
                    exhausted: true,
                }
            );
        }
    }

    #[test]
    fn auxiliary_focus_concurrent_reservations_never_cross_limit_for_five_rounds() {
        for max_attempts in [1_u32, 2, 10] {
            for _ in 0..5 {
                let budget = Arc::new(AuxiliaryAttemptBudget::new(max_attempts));
                let threads = (0..64)
                    .map(|index| {
                        let budget = budget.clone();
                        std::thread::spawn(move || {
                            let kind = if index % 2 == 0 {
                                AuxiliaryAttemptKind::TokenRefresh
                            } else {
                                AuxiliaryAttemptKind::ProfileDiscovery
                            };
                            budget.reserve(kind).is_ok()
                        })
                    })
                    .collect::<Vec<_>>();
                let reserved = threads
                    .into_iter()
                    .map(|thread| thread.join().expect("auxiliary reservation thread"))
                    .filter(|reserved| *reserved)
                    .count() as u32;
                let snapshot = budget.snapshot();
                assert_eq!(reserved, max_attempts);
                assert_eq!(snapshot.consumed, max_attempts);
                assert_eq!(
                    snapshot.token_refresh_attempts + snapshot.profile_discovery_attempts,
                    max_attempts
                );
                assert!(snapshot.exhausted);
            }
        }
    }

    #[test]
    fn auxiliary_focus_default_and_clamps_are_independent_from_inference() {
        let defaulted = InferenceAttemptBudget::new(4);
        assert_eq!(
            defaulted.auxiliary_snapshot().max_attempts,
            DEFAULT_AUXILIARY_UPSTREAM_MAX_ATTEMPTS
        );
        let clamped_low = InferenceAttemptBudget::with_auxiliary_max_attempts(4, 0);
        assert_eq!(clamped_low.auxiliary_snapshot().max_attempts, 1);
        let clamped_high = InferenceAttemptBudget::with_auxiliary_max_attempts(1, u32::MAX);
        assert_eq!(clamped_high.auxiliary_snapshot().max_attempts, 10);
        assert_eq!(clamped_high.snapshot().max_attempts, 1);
    }

    #[test]
    fn auxiliary_focus_availability_precheck_is_non_consuming_and_reserve_stays_authoritative() {
        for _ in 0..5 {
            let budget = AuxiliaryAttemptBudget::new(1);
            assert_eq!(
                budget.ensure_available(AuxiliaryAttemptKind::ProfileDiscovery),
                Ok(())
            );
            assert_eq!(budget.snapshot().consumed, 0);
            assert_eq!(budget.reserve(AuxiliaryAttemptKind::TokenRefresh), Ok(1));
            let error = budget
                .ensure_available(AuxiliaryAttemptKind::ProfileDiscovery)
                .unwrap_err();
            assert_eq!(error.consumed, 1);
            assert_eq!(budget.snapshot().profile_discovery_attempts, 0);
        }
    }

    #[test]
    fn latency_attribution_accumulates_dispatch_and_header_wait_without_touching_attempt_budget() {
        let budget = InferenceAttemptBudget::new(4);
        budget.record_credential_dispatch_elapsed(Duration::from_millis(17));
        budget.record_credential_dispatch_elapsed(Duration::from_millis(23));
        budget.record_upstream_header_wait(Duration::from_millis(5));
        budget.record_upstream_header_wait(Duration::from_millis(11));

        assert_eq!(budget.credential_dispatch_elapsed_ms(), Some(40));
        assert_eq!(budget.upstream_header_wait_ms(), Some(16));
        assert_eq!(budget.snapshot().consumed, 0);
    }

    #[test]
    fn latency_attribution_omits_zero_values_for_legacy_records() {
        let budget = InferenceAttemptBudget::new(4);
        assert_eq!(budget.credential_dispatch_elapsed_ms(), None);
        assert_eq!(budget.upstream_header_wait_ms(), None);
    }
}
