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
    cache_blocks: impl Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
    suppress_first_turn_fallback_read: impl Fn() -> bool,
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
    let ProjectionOutputs {
        profile,
        prefix_tool_prompt_cache_plan,
        stable_segment_cache_policy,
        simulated_usage,
        reported_policy,
        prefix_tool_plus,
        bounded_final_caps,
    } = projection_strategy(policy.prompt_cache_strategy_type).project(
        &ProjectionStrategyContext {
            policy,
            capabilities,
            stream,
            raw_input_tokens,
            prompt_cache_supported,
            min_cacheable_tokens,
            ignored_keys,
            canonicalization_mode,
            implicit_cache_profile,
            prompt_cache: &prompt_cache,
            prompt_cache_bounds,
            scope: &scope,
            reported_usage: &reported_usage,
        },
        &cache_blocks,
        &suppress_first_turn_fallback_read,
    )?;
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
        bounded_final_caps,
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

/// 可插拔投影策略：每种缓存策略把自己的 profile/plan/模拟用量、reported usage 策略、
/// prefix_tool_plus 投影与 bounded 终值标志全部封装在一个实现里（与原 build_template 的三处 match
/// 逐字节一致，fastrand 调用顺序保持）。`projection_strategy()` 是唯一分发点。
pub(crate) struct ProjectionStrategyContext<'a> {
    policy: &'a ResolvedShapingPolicy,
    capabilities: UsageCapabilities,
    stream: bool,
    raw_input_tokens: i32,
    prompt_cache_supported: bool,
    min_cacheable_tokens: i32,
    ignored_keys: &'static [&'static str],
    canonicalization_mode: CacheCanonicalizationMode,
    implicit_cache_profile: bool,
    prompt_cache: &'a Arc<PromptCacheTracker>,
    prompt_cache_bounds: PromptCacheBounds,
    scope: &'a Option<PromptCacheScope>,
    reported_usage: &'a crate::config::ReportedUsagePathPolicy,
}

impl ProjectionStrategyContext<'_> {
    fn cache_profile_input(&self) -> super::tracker::CacheProfileInput<'_> {
        super::tracker::CacheProfileInput {
            total_input_tokens: self.raw_input_tokens,
            min_cacheable_tokens: self.min_cacheable_tokens,
            ignored_keys: self.ignored_keys,
            canonicalization_mode: self.canonicalization_mode,
            implicit_cache_profile: self.implicit_cache_profile,
        }
    }
    fn capped(&self, policy: Option<ReportedCacheUsagePolicy>) -> Option<ReportedCacheUsagePolicy> {
        policy.map(|policy| policy.with_usage_capabilities(self.capabilities))
    }
}

pub(crate) struct ProjectionOutputs {
    profile: Option<PromptCacheProfile>,
    prefix_tool_prompt_cache_plan: Option<PrefixToolPromptCachePlan>,
    stable_segment_cache_policy: Option<StableSegmentCachePolicy>,
    simulated_usage: Option<CacheSimulation>,
    reported_policy: Option<ReportedCacheUsagePolicy>,
    prefix_tool_plus: Option<ExternalPrefixToolPlusProjection>,
    bounded_final_caps: bool,
}

pub(crate) trait ProjectionStrategy: Sync {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs>;
}

fn empty_outputs(bounded_final_caps: bool) -> ProjectionOutputs {
    ProjectionOutputs {
        profile: None,
        prefix_tool_prompt_cache_plan: None,
        stable_segment_cache_policy: None,
        simulated_usage: None,
        reported_policy: None,
        prefix_tool_plus: None,
        bounded_final_caps,
    }
}

/// current / bounded 共用的高缓存投影；只有 bounded_final_caps 不同。
fn high_cache_project(
    ctx: &ProjectionStrategyContext,
    cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
    suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    bounded_final_caps: bool,
) -> Option<ProjectionOutputs> {
    if ctx.prompt_cache_supported
        && ctx.policy.prompt_cache_simulation_mode == PromptCacheSimulationMode::HighCache
    {
        let profile = ctx.prompt_cache.build_profile_from_blocks(
            cache_blocks(CacheBlockStrategy::Full)?,
            ctx.cache_profile_input(),
            true,
            true,
            suppress_first_turn_fallback_read(),
        );
        let prompt_usage = ctx.prompt_cache.compute_with_bounds(
            ctx.scope.clone(),
            profile.as_ref(),
            ctx.policy.prompt_cache_target_read_ratio,
            ctx.prompt_cache_bounds,
        );
        let simulated_usage = profile.as_ref().and_then(|profile| {
            CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
                prompt_usage,
                ctx.policy.prompt_cache_target_read_ratio,
                cache_amplification(ctx.policy, profile),
            )
        });
        let reported_policy = ReportedCacheUsagePolicy::from_path_policy(
            ctx.reported_usage.clone(),
            profile
                .as_ref()
                .map(|profile| profile.cache_jitter_seed())
                .unwrap_or(0)
                ^ fastrand::u64(..),
        );
        Some(ProjectionOutputs {
            profile,
            prefix_tool_prompt_cache_plan: None,
            stable_segment_cache_policy: None,
            simulated_usage,
            reported_policy: ctx.capped(reported_policy),
            prefix_tool_plus: None,
            bounded_final_caps,
        })
    } else {
        Some(empty_outputs(bounded_final_caps))
    }
}

/// 不整形：不产出任何本地模拟，usage 原样透传。
struct PassthroughProjection;
impl ProjectionStrategy for PassthroughProjection {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        _cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        _suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs> {
        let reported_policy = ReportedCacheUsagePolicy::from_path_policy(
            crate::config::ReportedUsagePathPolicy::disabled(),
            fastrand::u64(..),
        );
        Some(ProjectionOutputs {
            reported_policy: ctx.capped(reported_policy),
            ..empty_outputs(false)
        })
    }
}

/// 无缓存：请求侧已剥掉 `cache_control`，上游不会缓存，这里同样不产出模拟。
struct NoCacheProjection;
impl ProjectionStrategy for NoCacheProjection {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        _cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        _suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs> {
        let reported_policy = ReportedCacheUsagePolicy::from_path_policy(
            crate::config::ReportedUsagePathPolicy::disabled(),
            fastrand::u64(..),
        );
        Some(ProjectionOutputs {
            reported_policy: ctx.capped(reported_policy),
            ..empty_outputs(false)
        })
    }
}

struct CurrentHighCacheProjection;
impl ProjectionStrategy for CurrentHighCacheProjection {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs> {
        high_cache_project(ctx, cache_blocks, suppress_first_turn_fallback_read, false)
    }
}

struct BoundedHighCacheProjection;
impl ProjectionStrategy for BoundedHighCacheProjection {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs> {
        high_cache_project(ctx, cache_blocks, suppress_first_turn_fallback_read, true)
    }
}

struct PrefixToolProjection;
impl ProjectionStrategy for PrefixToolProjection {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        _suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs> {
        if !ctx.prompt_cache_supported {
            return Some(empty_outputs(false));
        }
        let plan = ctx.prompt_cache.compute_prefix_tool_from_blocks(
            ctx.scope.clone(),
            cache_blocks(CacheBlockStrategy::PrefixTool(
                ctx.policy.prefix_tool_cache_policy.normalized(),
            ))?,
            ctx.cache_profile_input(),
            ctx.prompt_cache_bounds,
            ctx.policy.prefix_tool_cache_policy,
        );
        let normalized = ctx.policy.prefix_tool_cache_policy.normalized();
        let simulated_usage =
            CacheSimulation::from_prompt_cache_split_input_with_reported_input_range(
                plan.usage(),
                normalized.reported_input_min_tokens,
                normalized.reported_input_max_tokens,
                plan.cache_jitter_seed(),
            );
        let reported_policy = ctx
            .reported_usage
            .enabled
            .then(|| {
                ReportedCacheUsagePolicy::from_path_policy(
                    ctx.reported_usage.clone(),
                    fastrand::u64(..),
                )
            })
            .flatten();
        Some(ProjectionOutputs {
            profile: None,
            prefix_tool_prompt_cache_plan: Some(plan),
            stable_segment_cache_policy: None,
            simulated_usage,
            reported_policy: ctx.capped(reported_policy),
            prefix_tool_plus: None,
            bounded_final_caps: false,
        })
    }
}

struct PrefixToolPlusProjection;
impl ProjectionStrategy for PrefixToolPlusProjection {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        _suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs> {
        let (prefix_tool_prompt_cache_plan, simulated_usage) = if ctx.prompt_cache_supported {
            let plan = ctx.prompt_cache.compute_prefix_tool_from_blocks(
                ctx.scope.clone(),
                cache_blocks(CacheBlockStrategy::PrefixTool(
                    ctx.policy.prefix_tool_plus_cache_policy.tracker_policy(),
                ))?,
                ctx.cache_profile_input(),
                ctx.prompt_cache_bounds,
                ctx.policy.prefix_tool_plus_cache_policy.tracker_policy(),
            );
            let simulated_usage = CacheSimulation::from_prompt_cache_split_input(plan.usage());
            (Some(plan), simulated_usage)
        } else {
            (None, None)
        };
        let prefix_tool_plus = Some(ExternalPrefixToolPlusProjection {
            policy: ctx.policy.prefix_tool_plus_cache_policy,
            stream: ctx.stream,
            raw_input_tokens: ctx.raw_input_tokens,
            seed: prefix_tool_prompt_cache_plan
                .as_ref()
                .map(|plan| plan.cache_jitter_seed())
                .unwrap_or(0)
                ^ fastrand::u64(..),
        });
        Some(ProjectionOutputs {
            profile: None,
            prefix_tool_prompt_cache_plan,
            stable_segment_cache_policy: None,
            simulated_usage,
            reported_policy: None,
            prefix_tool_plus,
            bounded_final_caps: false,
        })
    }
}

struct StableSegmentCacheProjection;
impl ProjectionStrategy for StableSegmentCacheProjection {
    fn project(
        &self,
        ctx: &ProjectionStrategyContext,
        cache_blocks: &dyn Fn(CacheBlockStrategy) -> Option<Vec<CacheBlock>>,
        _suppress_first_turn_fallback_read: &dyn Fn() -> bool,
    ) -> Option<ProjectionOutputs> {
        if !ctx.prompt_cache_supported {
            return Some(empty_outputs(false));
        }
        let profile = ctx.prompt_cache.build_profile_from_blocks(
            cache_blocks(CacheBlockStrategy::StableSegment(
                ctx.policy.stable_segment_cache_policy.normalized(),
            ))?,
            ctx.cache_profile_input(),
            false,
            false,
            false,
        );
        Some(ProjectionOutputs {
            profile,
            prefix_tool_prompt_cache_plan: None,
            stable_segment_cache_policy: Some(ctx.policy.stable_segment_cache_policy),
            simulated_usage: None,
            reported_policy: None,
            prefix_tool_plus: None,
            bounded_final_caps: false,
        })
    }
}

static NO_CACHE_PROJECTION: NoCacheProjection = NoCacheProjection;
static PASSTHROUGH_PROJECTION: PassthroughProjection = PassthroughProjection;
static CURRENT_HIGH_CACHE_PROJECTION: CurrentHighCacheProjection = CurrentHighCacheProjection;
static BOUNDED_HIGH_CACHE_PROJECTION: BoundedHighCacheProjection = BoundedHighCacheProjection;
static PREFIX_TOOL_PROJECTION: PrefixToolProjection = PrefixToolProjection;
static PREFIX_TOOL_PLUS_PROJECTION: PrefixToolPlusProjection = PrefixToolPlusProjection;
static STABLE_SEGMENT_CACHE_PROJECTION: StableSegmentCacheProjection = StableSegmentCacheProjection;

/// 投影策略注册表：枚举 key → 投影实现。唯一的分发点。
pub(crate) fn projection_strategy(
    strategy_type: PromptCacheStrategyType,
) -> &'static dyn ProjectionStrategy {
    match strategy_type {
        PromptCacheStrategyType::NoCache => &NO_CACHE_PROJECTION,
        PromptCacheStrategyType::Passthrough => &PASSTHROUGH_PROJECTION,
        PromptCacheStrategyType::CurrentHighCache => &CURRENT_HIGH_CACHE_PROJECTION,
        PromptCacheStrategyType::BoundedHighCache => &BOUNDED_HIGH_CACHE_PROJECTION,
        PromptCacheStrategyType::PrefixTool => &PREFIX_TOOL_PROJECTION,
        PromptCacheStrategyType::PrefixToolPlus => &PREFIX_TOOL_PLUS_PROJECTION,
        PromptCacheStrategyType::StableSegmentCache => &STABLE_SEGMENT_CACHE_PROJECTION,
    }
}
