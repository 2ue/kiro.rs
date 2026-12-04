use std::sync::Arc;

use parking_lot::Mutex as SyncMutex;

use super::cost_floor::{
    AccountUsageUplift, apply_account_bounded_final_caps, apply_account_usage_cost_floor,
    effective_external_raw_usage_for_estimate_repair,
};
use super::creation_control::PromptCacheCreationController;
use super::tracker::{
    PrefixToolPromptCachePlan, PromptCacheBounds, PromptCacheProfile, PromptCacheScope,
    PromptCacheTracker, StableSegmentPromptCachePlan,
};
use super::{CacheSimulation, CacheUsage, RawUsage, ReportedCacheUsagePolicy};
use crate::billing::catalog::PricingCatalog;
use crate::common::contracts::platform::Platform;
use crate::common::contracts::projection::UsageProjectionMode;
use crate::config::{PromptCacheCreationControlConfig, StableSegmentCachePolicy};

#[derive(Debug, Default)]
pub(crate) struct ExternalUsageProjectionState {
    committed_controlled_usage: Option<CacheUsage>,
    observed_cache_read_evidence: bool,
    /// The channel reported a 1-hour cache write in any usage event of this response.
    observed_upstream_1h_write: bool,
}

/// 前缀追踪 Plus 策略在账号上的整形参数。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExternalPrefixToolPlusProjection {
    pub(crate) policy: crate::config::PrefixToolPlusCachePolicy,
    pub(crate) stream: bool,
    pub(crate) raw_input_tokens: i32,
    pub(crate) seed: u64,
}

impl ExternalPrefixToolPlusProjection {
    pub(crate) fn shaper(&self) -> crate::shaping::prefix_tool_plus::PrefixToolPlusShaper {
        crate::shaping::prefix_tool_plus::PrefixToolPlusShaper::new(
            self.policy,
            self.stream,
            self.raw_input_tokens,
            self.seed,
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ExternalUsageProjectionContext {
    pub(crate) mode: UsageProjectionMode,
    pub(crate) platform: Platform,
    pub(crate) capabilities: super::UsageCapabilities,
    pub(crate) raw_input_tokens: i32,
    pub(crate) cache_state_enabled: bool,
    pub(crate) credential_key: Option<String>,
    pub(crate) model: String,
    pub(crate) simulated_usage: Option<CacheSimulation>,
    pub(crate) reported_policy: Option<ReportedCacheUsagePolicy>,
    pub(crate) scope: Option<PromptCacheScope>,
    pub(crate) prompt_cache: Arc<PromptCacheTracker>,
    pub(crate) prompt_cache_profile: Option<PromptCacheProfile>,
    pub(crate) prefix_tool_prompt_cache_plan: Option<PrefixToolPromptCachePlan>,
    pub(crate) stable_segment_prompt_cache_plan: Option<StableSegmentPromptCachePlan>,
    pub(crate) stable_segment_cache_policy: Option<StableSegmentCachePolicy>,
    pub(crate) prompt_cache_target_read_ratio: f64,
    pub(crate) prompt_cache_bounds: PromptCacheBounds,
    pub(crate) prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pub(crate) prompt_cache_creation_control: PromptCacheCreationControlConfig,
    pub(crate) pricing_catalog: Arc<PricingCatalog>,
    pub(crate) uplift_percent: u32,
    pub(crate) cost_floor_enabled: bool,
    pub(crate) cost_floor_margin_percent: u32,
    pub(crate) output_uplift_min_tokens: i32,
    pub(crate) output_uplift_percent: u32,
    pub(crate) prefix_tool_plus: Option<ExternalPrefixToolPlusProjection>,
    /// `bounded_high_cache`：最终下游 usage 按上下限收口，收口之后不再改写。
    pub(crate) bounded_final_caps: bool,
    pub(crate) bounded_seed: u64,
    /// 路由 hitShaping 参数：收口时提供读取倍数上限和读写最小值。
    pub(crate) cache_hit_shaping_policy: crate::config::CacheHitShapingPolicy,
    /// 账号缓存写入时长（路由 `cacheTtl.account`）与请求里的 `cache_control.ttl`，
    /// 在投影输出时结合渠道返回的拆分统一决定。
    pub(crate) cache_ttl_mode: crate::config::CacheTtlMode,
    pub(crate) request_cache_ttl: crate::shaping::ttl::RequestCacheTtl,
    pub(crate) state: Arc<SyncMutex<ExternalUsageProjectionState>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProjectedExternalUsage {
    pub(crate) request_input_tokens: i32,
    pub(crate) shaped: CacheUsage,
    pub(crate) reported: CacheUsage,
}

pub(crate) fn project_usage(
    upstream_raw_usage: Option<CacheUsage>,
    fallback_output_tokens: i32,
    current_event_cache_read_evidence: bool,
    projection: Option<&ExternalUsageProjectionContext>,
    commit_cache_state: bool,
    response_output_estimate: Option<i32>,
) -> Option<ProjectedExternalUsage> {
    let projection = projection?;
    if projection.mode != UsageProjectionMode::CurrentPathPolicy {
        return None;
    }
    let response_output_estimate = response_output_estimate.unwrap_or(0).max(0);
    let output_tokens = upstream_raw_usage
        .map(|usage| usage.output_tokens.max(response_output_estimate))
        .unwrap_or_else(|| fallback_output_tokens.max(response_output_estimate));
    let upstream_cache_read_evidence =
        projection.observe_cache_read_evidence(current_event_cache_read_evidence);
    let computed = projection
        .simulated_usage
        .map(|simulation| {
            CacheSimulation::to_usage(simulation, projection.raw_input_tokens, output_tokens)
        })
        .unwrap_or_else(|| CacheUsage {
            total_input_tokens: projection.raw_input_tokens,
            input_tokens: projection.raw_input_tokens,
            output_tokens,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        });
    let plus_shaper = projection.prefix_tool_plus.map(|plus| plus.shaper());
    let computed = projection.normalize_cache_creation(computed);
    let computed = plus_shaper
        .map(|shaper| shaper.amplify(computed))
        .unwrap_or(computed);
    let computed = projection.normalize_cache_creation(computed);
    if commit_cache_state {
        projection.mark_committed(computed);
    }
    let controlled = if let Some(shaper) = plus_shaper {
        match shaper.frequency_control() {
            Some(config)
                if projection.capabilities.has_cache_creation && projection.cache_state_enabled =>
            {
                projection
                    .prompt_cache_creation_controller
                    .preview_success_with_mode(
                        projection.scope.as_ref(),
                        config,
                        computed,
                        projection.credential_key.as_deref(),
                        Some(projection.model.as_str()),
                        true,
                    )
            }
            _ => computed,
        }
    } else if projection.capabilities.has_cache_creation
        && projection.cache_state_enabled
        && projection.reported_policy.is_some()
    {
        projection
            .prompt_cache_creation_controller
            .preview_success_with_context(
                projection.scope.as_ref(),
                projection.prompt_cache_creation_control,
                computed,
                projection.credential_key.as_deref(),
                Some(projection.model.as_str()),
            )
    } else {
        computed
    };
    let reported_policy = projection.reported_policy.clone().map(|policy| {
        policy.with_cache_read_evidence(
            projection.capabilities,
            upstream_cache_read_evidence || controlled.cache_read_input_tokens > 0,
        )
    });
    let raw_usage = RawUsage::uncached(projection.raw_input_tokens, output_tokens);
    let shaped = reported_policy
        .clone()
        .map(|policy| {
            controlled.with_reported_cache_usage_policy_and_raw_evidence(
                policy,
                raw_usage,
                upstream_cache_read_evidence,
            )
        })
        .unwrap_or(controlled);
    let shaped = reported_policy
        .clone()
        .map(|policy| {
            let shaped = policy.apply_final_input_guard(shaped);
            policy.apply_final_standard_cache_guards(shaped)
        })
        .unwrap_or(shaped);
    let shaped = plus_shaper
        .map(|shaper| {
            let pricing = projection.shaping_pricing();
            if projection.platform == Platform::Claude {
                shaper.finalize(computed, controlled, pricing, raw_usage.to_cache_usage())
            } else {
                shaper.finalize_for_platform(
                    computed,
                    controlled,
                    pricing,
                    raw_usage.to_cache_usage(),
                    projection.platform,
                )
            }
        })
        .unwrap_or(shaped);
    let shaped = projection.normalize_cache_creation(shaped);
    let projected = shaped
        .with_account_usage_uplift(projection.uplift_percent)
        .with_account_output_uplift(
            projection.output_uplift_min_tokens,
            projection.output_uplift_percent,
        );
    let projected = reported_policy
        .clone()
        .map(|policy| policy.apply_final_standard_cache_guards(projected))
        .unwrap_or(projected);
    let projected = reported_policy
        .clone()
        .map(|policy| policy.apply_final_output_guard_to_usage(projected))
        .unwrap_or(projected);
    let parsed_or_estimated_raw = upstream_raw_usage.unwrap_or(CacheUsage {
        total_input_tokens: projection.raw_input_tokens,
        input_tokens: projection.raw_input_tokens,
        output_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    });
    let raw_for_floor = effective_external_raw_usage_for_estimate_repair(
        parsed_or_estimated_raw,
        projection.raw_input_tokens,
        response_output_estimate,
    );
    let projected = projection.normalize_cache_creation(projected);
    let projected = apply_account_usage_cost_floor(projected, raw_for_floor, projection);
    let projected = apply_account_bounded_final_caps(projected, controlled, projection);
    // The route's cache TTL mode decides the final 5m/1h split, after every shaping step.
    let write_ttl = projection.resolve_write_ttl(upstream_raw_usage.as_ref());
    let projected = if projection.capabilities.has_cache_write_ttl_split {
        projected.with_cache_creation_ttl(write_ttl)
    } else {
        projected
    };
    let projected = projection.normalize_cache_creation(projected);
    Some(ProjectedExternalUsage {
        request_input_tokens: projection.raw_input_tokens,
        shaped,
        reported: projected,
    })
}

impl ExternalUsageProjectionContext {
    pub(crate) fn normalize_cache_creation(&self, mut usage: CacheUsage) -> CacheUsage {
        if self.capabilities.has_cache_creation {
            return usage;
        }
        usage.input_tokens = usage
            .input_tokens
            .max(0)
            .saturating_add(usage.cache_creation_input_tokens.max(0));
        usage.cache_creation_input_tokens = 0;
        usage.cache_creation_5m_input_tokens = 0;
        usage.cache_creation_1h_input_tokens = 0;
        usage.total_input_tokens = usage
            .input_tokens
            .saturating_add(usage.cache_read_input_tokens.max(0));
        usage
    }

    pub(crate) fn shaping_pricing(&self) -> Option<crate::billing::pricing::ModelPricing> {
        self.pricing_catalog
            .model_pricing_for_platform(self.platform, &self.model)
    }

    pub(crate) fn observe_cache_read_evidence(&self, observed: bool) -> bool {
        let mut state = self.state.lock();
        state.observed_cache_read_evidence |= observed;
        state.observed_cache_read_evidence
    }

    pub(crate) fn mark_committed(&self, usage: CacheUsage) {
        let mut state = self.state.lock();
        state.committed_controlled_usage = Some(usage);
    }

    /// Resolves the reported cache write TTL for this response. `upstream_usage` is the
    /// channel's own usage of the current event; once any event reports a 1-hour write the
    /// channel counts as having marked 1h for the rest of the response.
    pub(crate) fn resolve_write_ttl(
        &self,
        upstream_usage: Option<&CacheUsage>,
    ) -> crate::shaping::ttl::CacheWriteTtl {
        let mut state = self.state.lock();
        state.observed_upstream_1h_write |=
            upstream_usage.is_some_and(|usage| usage.cache_creation_1h_input_tokens > 0);
        crate::shaping::ttl::resolve_cache_write_ttl(
            self.cache_ttl_mode,
            self.request_cache_ttl,
            state.observed_upstream_1h_write,
        )
    }

    pub(crate) fn record_success(&self) {
        let Some(usage) = self.state.lock().committed_controlled_usage else {
            return;
        };
        if !self.cache_state_enabled {
            return;
        }
        let bounds = self.prompt_cache_bounds;
        if let Some(plus) = self.prefix_tool_plus {
            if let Some(config) = plus
                .shaper()
                .frequency_control()
                .filter(|_| self.capabilities.has_cache_creation)
            {
                let _ = self
                    .prompt_cache_creation_controller
                    .apply_success_with_mode(
                        self.scope.as_ref(),
                        config,
                        usage,
                        self.credential_key.as_deref(),
                        Some(self.model.as_str()),
                        true,
                    );
            }
        } else if self.capabilities.has_cache_creation && self.reported_policy.is_some() {
            let _ = self
                .prompt_cache_creation_controller
                .apply_success_with_context(
                    self.scope.as_ref(),
                    self.prompt_cache_creation_control,
                    usage,
                    self.credential_key.as_deref(),
                    Some(self.model.as_str()),
                );
        }
        if let Some(plan) = self.prefix_tool_prompt_cache_plan.as_ref() {
            self.prompt_cache.commit_prefix_tool_success_with_bounds(
                self.scope.clone(),
                plan,
                bounds,
            );
        } else if let Some(plan) = self.stable_segment_prompt_cache_plan.as_ref() {
            self.prompt_cache.commit_stable_segment_success_with_bounds(
                self.scope.clone(),
                plan,
                bounds,
                self.stable_segment_cache_policy.unwrap_or_default(),
            );
        } else {
            self.prompt_cache.update_with_bounds(
                self.scope.clone(),
                self.prompt_cache_profile.as_ref(),
                self.prompt_cache_target_read_ratio,
                bounds,
            );
        }
    }
}

#[cfg(test)]
#[path = "projection_g4_tests.rs"]
mod g4_tests;
