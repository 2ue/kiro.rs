use std::sync::Arc;

use parking_lot::Mutex as SyncMutex;

use super::creation_control::PromptCacheCreationController;
use super::policy::ResolvedShapingPolicy;
use super::projection::{
    ExternalPrefixToolPlusProjection, ExternalUsageProjectionContext, ExternalUsageProjectionState,
};
use super::tracker::{
    PrefixToolPromptCachePlan, PromptCacheBounds, PromptCacheProfile, PromptCacheScope,
    PromptCacheTracker, StableSegmentPromptCachePlan,
};
use super::{
    CacheAmplification, CacheSimulation, CacheWriteTtl, ReportedCacheUsagePolicy, RequestCacheTtl,
    UsageCapabilities,
};
use crate::billing::catalog::PricingCatalog;
use crate::common::cache_value::CacheCanonicalizationMode;
use crate::common::contracts::cache::CacheBlock;
use crate::common::contracts::platform::Platform;
use crate::common::contracts::projection::UsageProjectionMode;
use crate::config::{
    PromptCacheCreationControlConfig, PromptCacheSimulationMode, PromptCacheStrategyType,
    StableSegmentCachePolicy,
};
use crate::platform::CacheBlockStrategy;

pub(crate) struct ProjectionTemplateInput<'a> {
    pub(crate) policy: &'a ResolvedShapingPolicy,
    pub(crate) platform: Platform,
    pub(crate) capabilities: UsageCapabilities,
    pub(crate) stream: bool,
    pub(crate) model: String,
    pub(crate) raw_input_tokens: i32,
    pub(crate) prompt_cache_supported: bool,
    pub(crate) stable_conversation_id: Option<String>,
    pub(crate) min_cacheable_tokens: i32,
    pub(crate) ignored_keys: &'static [&'static str],
    pub(crate) canonicalization_mode: CacheCanonicalizationMode,
    pub(crate) implicit_cache_profile: bool,
    pub(crate) request_cache_ttl: RequestCacheTtl,
    pub(crate) prompt_cache: Arc<PromptCacheTracker>,
    pub(crate) prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pub(crate) pricing_catalog: Arc<PricingCatalog>,
    pub(crate) uplift_percent: u32,
    pub(crate) cost_floor_enabled: bool,
    pub(crate) cost_floor_margin_percent: u32,
    pub(crate) output_uplift_min_tokens: i32,
    pub(crate) output_uplift_percent: u32,
}

pub(crate) fn template_enabled(policy: &ResolvedShapingPolicy, stream: bool) -> bool {
    let reported_usage = policy.reported_usage.policy_for_path("");
    if !stream && reported_usage.skip_non_stream_usage_projection {
        return false;
    }
    if !reported_usage.enabled
        && policy
            .prompt_cache_strategy_type
            .uses_high_cache_simulation()
    {
        return false;
    }
    true
}

#[derive(Clone)]
pub(crate) struct ExternalUsageProjectionTemplate {
    uplift_percent: u32,
    cost_floor_enabled: bool,
    cost_floor_margin_percent: u32,
    output_uplift_min_tokens: i32,
    output_uplift_percent: u32,
    platform: Platform,
    capabilities: UsageCapabilities,
    raw_input_tokens: i32,
    cache_state_enabled: bool,
    model: String,
    simulated_usage: Option<CacheSimulation>,
    reported_policy: Option<ReportedCacheUsagePolicy>,
    scope: Option<PromptCacheScope>,
    prompt_cache: Arc<PromptCacheTracker>,
    prompt_cache_profile: Option<PromptCacheProfile>,
    prefix_tool_prompt_cache_plan: Option<PrefixToolPromptCachePlan>,
    stable_segment_prompt_cache_plan: Option<StableSegmentPromptCachePlan>,
    stable_segment_cache_policy: Option<StableSegmentCachePolicy>,
    prompt_cache_target_read_ratio: f64,
    prompt_cache_bounds: PromptCacheBounds,
    prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    prompt_cache_creation_control: PromptCacheCreationControlConfig,
    pricing_catalog: Arc<PricingCatalog>,
    prefix_tool_plus: Option<ExternalPrefixToolPlusProjection>,
    bounded_final_caps: bool,
    cache_hit_shaping_policy: crate::config::CacheHitShapingPolicy,
    cache_ttl_mode: crate::config::CacheTtlMode,
    request_cache_ttl: crate::common::contracts::usage::RequestCacheTtl,
}

impl ExternalUsageProjectionTemplate {
    pub(crate) fn matches_config(
        &self,
        uplift_percent: u32,
        cost_floor_enabled: bool,
        cost_floor_margin_percent: u32,
        output_uplift_min_tokens: i32,
        output_uplift_percent: u32,
    ) -> bool {
        self.uplift_percent == uplift_percent
            && self.cost_floor_enabled == cost_floor_enabled
            && self.cost_floor_margin_percent == cost_floor_margin_percent.min(200)
            && self.output_uplift_min_tokens == output_uplift_min_tokens.max(0)
            && self.output_uplift_percent == output_uplift_percent.min(200)
    }

    pub(crate) fn context_for_account(
        &self,
        mode: UsageProjectionMode,
        credential_key: Option<String>,
    ) -> ExternalUsageProjectionContext {
        let (scope, simulated_usage, stable_segment_prompt_cache_plan) =
            if let Some(policy) = self.stable_segment_cache_policy {
                let scope = self.scope.clone();
                let plan = self
                    .prompt_cache
                    .compute_stable_segment_with_profile_bounds(
                        scope.clone(),
                        self.prompt_cache_profile.clone(),
                        self.prompt_cache_bounds,
                        policy,
                    );
                let policy = policy.normalized();
                let simulated_usage =
                    CacheSimulation::from_prompt_cache_split_input_with_reported_input_range(
                        plan.usage(),
                        policy.reported_input_min_tokens,
                        policy.reported_input_max_tokens,
                        plan.cache_jitter_seed(),
                    );
                (scope, simulated_usage, Some(plan))
            } else {
                (
                    self.scope.clone(),
                    self.simulated_usage,
                    self.stable_segment_prompt_cache_plan.clone(),
                )
            };

        ExternalUsageProjectionContext {
            mode,
            platform: self.platform,
            capabilities: self.capabilities,
            raw_input_tokens: self.raw_input_tokens,
            cache_state_enabled: self.cache_state_enabled,
            credential_key,
            model: self.model.clone(),
            simulated_usage,
            reported_policy: self.reported_policy.clone(),
            scope,
            prompt_cache: self.prompt_cache.clone(),
            prompt_cache_profile: self.prompt_cache_profile.clone(),
            prefix_tool_prompt_cache_plan: self.prefix_tool_prompt_cache_plan.clone(),
            stable_segment_prompt_cache_plan,
            stable_segment_cache_policy: self.stable_segment_cache_policy,
            prompt_cache_target_read_ratio: self.prompt_cache_target_read_ratio,
            prompt_cache_bounds: self.prompt_cache_bounds,
            prompt_cache_creation_controller: self.prompt_cache_creation_controller.clone(),
            prompt_cache_creation_control: self.prompt_cache_creation_control,
            pricing_catalog: self.pricing_catalog.clone(),
            uplift_percent: self.uplift_percent,
            cost_floor_enabled: self.cost_floor_enabled,
            cost_floor_margin_percent: self.cost_floor_margin_percent,
            output_uplift_min_tokens: self.output_uplift_min_tokens,
            output_uplift_percent: self.output_uplift_percent,
            prefix_tool_plus: self.prefix_tool_plus,
            bounded_final_caps: self.bounded_final_caps,
            bounded_seed: fastrand::u64(..),
            cache_hit_shaping_policy: self.cache_hit_shaping_policy,
            cache_ttl_mode: self.cache_ttl_mode,
            request_cache_ttl: self.request_cache_ttl,
            state: Arc::new(SyncMutex::new(ExternalUsageProjectionState::default())),
        }
    }
}

pub(crate) fn build_template(
    input: ProjectionTemplateInput<'_>,
    cache_blocks: impl FnOnce(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
    suppress_first_turn_fallback_read: impl FnOnce() -> bool,
) -> Option<ExternalUsageProjectionTemplate> {
    let ProjectionTemplateInput {
        policy,
        platform,
        capabilities,
        stream,
        model,
        raw_input_tokens,
        prompt_cache_supported,
        stable_conversation_id,
        min_cacheable_tokens,
        ignored_keys,
        canonicalization_mode,
        implicit_cache_profile,
        request_cache_ttl,
        prompt_cache,
        prompt_cache_creation_controller,
        pricing_catalog,
        uplift_percent,
        cost_floor_enabled,
        cost_floor_margin_percent,
        output_uplift_min_tokens,
        output_uplift_percent,
    } = input;
    let reported_usage = policy.reported_usage.policy_for_path("");
    let prompt_cache_bounds = policy
        .prompt_cache_bounds
        .with_write_ttl(CacheWriteTtl::FiveMinutes);
    let cache_state_enabled = policy.prompt_cache_strategy_type != PromptCacheStrategyType::NoCache
        && prompt_cache_supported;
    let scope = cache_state_enabled
        .then(|| {
            prompt_cache_scope(
                stable_conversation_id.clone(),
                policy.prompt_cache_route_namespace.clone(),
            )
        })
        .flatten();
    let (profile, prefix_tool_prompt_cache_plan, stable_segment_cache_policy, simulated_usage) =
        match policy.prompt_cache_strategy_type {
            PromptCacheStrategyType::CurrentHighCache
            | PromptCacheStrategyType::BoundedHighCache
                if prompt_cache_supported
                    && policy.prompt_cache_simulation_mode
                        == PromptCacheSimulationMode::HighCache =>
            {
                let profile = prompt_cache.build_profile_from_blocks(
                    cache_blocks(CacheBlockStrategy::Full)?,
                    super::tracker::CacheProfileInput {
                        total_input_tokens: raw_input_tokens,
                        min_cacheable_tokens,
                        ignored_keys,
                        canonicalization_mode,
                        implicit_cache_profile,
                    },
                    true,
                    true,
                    suppress_first_turn_fallback_read(),
                );
                let prompt_usage = prompt_cache.compute_with_bounds(
                    scope.clone(),
                    profile.as_ref(),
                    policy.prompt_cache_target_read_ratio,
                    prompt_cache_bounds,
                );
                let simulated_usage = profile.as_ref().and_then(|profile| {
                    CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
                        prompt_usage,
                        policy.prompt_cache_target_read_ratio,
                        cache_amplification(policy, profile),
                    )
                });
                (profile, None, None, simulated_usage)
            }
            PromptCacheStrategyType::PrefixTool if prompt_cache_supported => {
                let plan = prompt_cache.compute_prefix_tool_from_blocks(
                    scope.clone(),
                    cache_blocks(CacheBlockStrategy::PrefixTool(
                        policy.prefix_tool_cache_policy.normalized(),
                    ))?,
                    super::tracker::CacheProfileInput {
                        total_input_tokens: raw_input_tokens,
                        min_cacheable_tokens,
                        ignored_keys,
                        canonicalization_mode,
                        implicit_cache_profile,
                    },
                    prompt_cache_bounds,
                    policy.prefix_tool_cache_policy,
                );
                let policy = policy.prefix_tool_cache_policy.normalized();
                let simulated_usage =
                    CacheSimulation::from_prompt_cache_split_input_with_reported_input_range(
                        plan.usage(),
                        policy.reported_input_min_tokens,
                        policy.reported_input_max_tokens,
                        plan.cache_jitter_seed(),
                    );
                (None, Some(plan), None, simulated_usage)
            }
            PromptCacheStrategyType::PrefixToolPlus if prompt_cache_supported => {
                let plan = prompt_cache.compute_prefix_tool_from_blocks(
                    scope.clone(),
                    cache_blocks(CacheBlockStrategy::PrefixTool(
                        policy.prefix_tool_plus_cache_policy.tracker_policy(),
                    ))?,
                    super::tracker::CacheProfileInput {
                        total_input_tokens: raw_input_tokens,
                        min_cacheable_tokens,
                        ignored_keys,
                        canonicalization_mode,
                        implicit_cache_profile,
                    },
                    prompt_cache_bounds,
                    policy.prefix_tool_plus_cache_policy.tracker_policy(),
                );
                let simulated_usage = CacheSimulation::from_prompt_cache_split_input(plan.usage());
                (None, Some(plan), None, simulated_usage)
            }
            PromptCacheStrategyType::StableSegmentCache if prompt_cache_supported => {
                let profile = prompt_cache.build_profile_from_blocks(
                    cache_blocks(CacheBlockStrategy::StableSegment(
                        policy.stable_segment_cache_policy.normalized(),
                    ))?,
                    super::tracker::CacheProfileInput {
                        total_input_tokens: raw_input_tokens,
                        min_cacheable_tokens,
                        ignored_keys,
                        canonicalization_mode,
                        implicit_cache_profile,
                    },
                    false,
                    false,
                    false,
                );
                (
                    profile,
                    None,
                    Some(policy.stable_segment_cache_policy),
                    None,
                )
            }
            _ => (None, None, None, None),
        };
    let reported_policy = match policy.prompt_cache_strategy_type {
        PromptCacheStrategyType::NoCache => ReportedCacheUsagePolicy::from_path_policy(
            crate::config::ReportedUsagePathPolicy::disabled(),
            fastrand::u64(..),
        ),
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache
            if prompt_cache_supported
                && policy.prompt_cache_simulation_mode == PromptCacheSimulationMode::HighCache =>
        {
            ReportedCacheUsagePolicy::from_path_policy(
                reported_usage,
                profile
                    .as_ref()
                    .map(|profile| profile.cache_jitter_seed())
                    .unwrap_or(0)
                    ^ fastrand::u64(..),
            )
        }
        PromptCacheStrategyType::PrefixTool if prompt_cache_supported => reported_usage
            .enabled
            .then(|| ReportedCacheUsagePolicy::from_path_policy(reported_usage, fastrand::u64(..)))
            .flatten(),
        PromptCacheStrategyType::CurrentHighCache
        | PromptCacheStrategyType::BoundedHighCache
        | PromptCacheStrategyType::PrefixTool
        | PromptCacheStrategyType::PrefixToolPlus
        | PromptCacheStrategyType::StableSegmentCache => None,
    };
    let reported_policy =
        reported_policy.map(|policy| policy.with_usage_capabilities(capabilities));
    let prefix_tool_plus = (policy.prompt_cache_strategy_type
        == PromptCacheStrategyType::PrefixToolPlus)
        .then(|| ExternalPrefixToolPlusProjection {
            policy: policy.prefix_tool_plus_cache_policy,
            stream,
            raw_input_tokens,
            seed: prefix_tool_prompt_cache_plan
                .as_ref()
                .map(|plan| plan.cache_jitter_seed())
                .unwrap_or(0)
                ^ fastrand::u64(..),
        });
    Some(ExternalUsageProjectionTemplate {
        uplift_percent,
        cost_floor_enabled,
        cost_floor_margin_percent: cost_floor_margin_percent.min(200),
        output_uplift_min_tokens: output_uplift_min_tokens.max(0),
        output_uplift_percent: output_uplift_percent.min(200),
        platform,
        capabilities,
        raw_input_tokens,
        cache_state_enabled,
        model,
        simulated_usage,
        reported_policy,
        scope,
        prompt_cache: prompt_cache.clone(),
        prompt_cache_profile: profile,
        prefix_tool_prompt_cache_plan,
        stable_segment_prompt_cache_plan: None,
        stable_segment_cache_policy,
        prompt_cache_target_read_ratio: policy.prompt_cache_target_read_ratio,
        prompt_cache_bounds,
        prompt_cache_creation_controller: prompt_cache_creation_controller.clone(),
        prompt_cache_creation_control: policy.prompt_cache_creation_control,
        pricing_catalog: pricing_catalog.clone(),
        prefix_tool_plus,
        bounded_final_caps: policy.prompt_cache_strategy_type
            == PromptCacheStrategyType::BoundedHighCache,
        cache_hit_shaping_policy: policy.cache_hit_shaping_policy,
        cache_ttl_mode: policy.cache_ttl_mode,
        request_cache_ttl,
    })
}

fn prompt_cache_scope(
    conversation_id: Option<String>,
    namespace: Option<String>,
) -> Option<PromptCacheScope> {
    Some(PromptCacheScope::new(conversation_id?, namespace))
}

fn cache_amplification(
    policy: &ResolvedShapingPolicy,
    profile: &PromptCacheProfile,
) -> Option<CacheAmplification> {
    Some(CacheAmplification::new(
        policy.prompt_cache_token_scale,
        policy.prompt_cache_max_simulated_input_tokens,
        policy.prompt_cache_cap_jitter_min_tokens,
        policy.prompt_cache_cap_jitter_max_tokens,
        policy.prompt_cache_scale_min_input_tokens,
        profile.cache_jitter_seed(),
    ))
}
