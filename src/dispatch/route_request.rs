use std::sync::Arc;
use tokio::time::Instant;

use crate::billing::catalog::PricingCatalog;
use crate::common::contracts::facts::RequestFacts;
use crate::common::contracts::models::ModelResolutionOutcome;
use crate::common::inference_attempt_budget::InferenceAttemptBudget;
use crate::config::CompiledRoutes;
use crate::models::catalog::ModelCapabilitiesCatalog;
use crate::platform::PlatformAdapter;
use crate::shaping::creation_control::PromptCacheCreationController;
use crate::shaping::tracker::PromptCacheTracker;
use crate::usage::UsageRecorder;

#[derive(Clone)]
pub struct RequestContext {
    pub facts: RequestFacts,
    pub adapter: &'static dyn PlatformAdapter,
    pub compiled_routes: Arc<CompiledRoutes>,
    pub route_index: usize,
    pub endpoint: String,
    pub request_id: String,
    pub error_id: String,
    pub request_api_key_id: Option<String>,
    pub ingress_id: Option<String>,
    pub(crate) budget: Arc<InferenceAttemptBudget>,
}

impl RequestContext {
    pub(crate) fn started_at(&self) -> Instant {
        self.budget.started_at().into()
    }
}

#[derive(Clone)]
pub struct DispatchServices {
    pub prompt_cache: Arc<PromptCacheTracker>,
    pub prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pub model_capabilities: Arc<ModelCapabilitiesCatalog>,
    pub pricing_catalog: Arc<PricingCatalog>,
    pub recorder: Arc<UsageRecorder>,
}

use super::*;

impl std::ops::Deref for DispatchRequest {
    type Target = crate::shaping::policy::ResolvedShapingPolicy;
    fn deref(&self) -> &Self::Target {
        &self.shaping
    }
}

#[cfg(test)]
impl std::ops::DerefMut for DispatchRequest {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.shaping)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchFeatureFlags {
    pub history_sanitize_enabled: bool,
    pub payload_guard_external_enabled: bool,
    pub payload_guard_initial_config: PayloadGuardConfig,
    pub payload_guard_retry_config: Option<PayloadGuardConfig>,
}

#[derive(Clone)]
pub struct DispatchRequest {
    pub ctx: RequestContext,
    pub services: Arc<DispatchServices>,
    pub shaping: Arc<crate::shaping::policy::ResolvedShapingPolicy>,
    /// Final entry bytes after optional route patches.
    pub effective_raw_body: Bytes,
    pub(crate) preparation_cache: Arc<DispatchRequestPreparationCache>,
    /// Original downstream bytes, retained for diagnostics and usage records.
    pub raw_body: Bytes,
    pub headers: HeaderMap,
    pub features: DispatchFeatureFlags,
    /// 调用方请求体里的原始模型名；返回给调用方的 `model` 一律用它，不暴露映射后或上游实际的模型。
    pub client_model: Option<String>,
    pub request_input_tokens: i32,
    pub resolution: ModelResolutionOutcome,
    pub route_subtype: UsageRouteSubtype,
    /// 流式首个语义输出前最多静默保留多久（与本地 `streamPreOutputHoldSecs` 一致，从请求开始计）。
    /// 到期且已缓冲 message_start 时提前提交并开始保活，放弃之后的首输出前换池；None 表示一直保留。
    pub stream_pre_output_hold: Option<Duration>,
    /// 提前提交模式下已打开的下游 SSE 通道。设置后，首个内容前的 message_start（usage 清零）
    /// 和 ping 直接写入通道，换池重放时不再重复发送 message_start。
    pub early_commit: Option<Arc<ExternalEarlyCommitDownstream>>,
    pub first_token_latency_ms: Arc<AtomicU64>,
    pub latency_trace: Arc<ExternalLatencyTraceState>,
    pub payload_breakdown: Option<PayloadByteBreakdown>,
    pub payload_guard_report: Option<PayloadGuardReport>,
}

impl DispatchRequest {
    pub(super) fn request_cache(
        &self,
    ) -> &'static dyn crate::platform::request_cache::RequestCacheCodec {
        self.ctx.adapter.request_cache()
    }

    pub(super) fn is_stream(&self) -> bool {
        self.request_cache().routing(&self.ctx.facts).is_stream()
    }

    pub(super) fn requested_model(&self) -> String {
        self.request_cache()
            .routing(&self.ctx.facts)
            .requested_model()
            .unwrap_or("unknown")
            .to_string()
    }

    pub(super) fn model_candidates_for_support(&self) -> [Option<&str>; 4] {
        let routing = self.request_cache().routing(&self.ctx.facts);
        [
            routing.provided_model,
            routing.model_hint,
            (matches!(
                self.resolution.source.as_deref(),
                Some("alias" | "family_normalized")
            ))
            .then_some(self.resolution.upstream_model.as_deref())
            .flatten(),
            None,
        ]
    }

    pub(super) fn model_cooldown_candidates(&self) -> Vec<String> {
        let routing = self.request_cache().routing(&self.ctx.facts);
        let mut out = Vec::new();
        for model in [
            routing.provided_model,
            routing.model_hint,
            self.resolution.upstream_model.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(normalized) = normalize_account_model_cooldown_key_model(model)
                .filter(|normalized| !out.iter().any(|existing| existing == normalized))
            {
                out.push(normalized);
            }
        }
        out
    }

    pub(super) fn requested_max_tokens(&self) -> Option<i32> {
        self.request_cache().requested_max_tokens(
            &self.ctx.facts,
            &self.raw_body,
            &self.effective_raw_body,
        )
    }

    pub(super) fn stable_conversation_id(&self) -> Option<String> {
        self.request_cache().stable_conversation_id(&self.ctx.facts)
    }

    pub(super) fn reset_preparation_cache(&mut self) {
        self.preparation_cache = Arc::new(DispatchRequestPreparationCache::default());
        self.ctx.facts =
            self.request_cache()
                .refresh(&self.ctx.facts, &self.raw_body, &self.effective_raw_body);
    }

    #[cfg(test)]
    pub(super) fn preparation_operation_counts(&self) -> ExternalRequestPreparationOperationCounts {
        let mut counts = self.preparation_cache.operation_counts();
        counts.raw_payload_parses = self
            .request_cache()
            .raw_payload_parse_count(&self.ctx.facts);
        counts
    }
}
