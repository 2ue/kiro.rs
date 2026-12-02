use std::sync::Arc;

use crate::config::*;

use super::tracker::PromptCacheBounds;

#[derive(Debug, Clone)]
pub struct ResolvedShapingPolicy {
    pub zero_usage_repair: ZeroUsageRepairPolicy,
    pub reported_usage: ReportedUsageConfig,
    pub prompt_cache_strategy_type: PromptCacheStrategyType,
    pub prompt_cache_simulation_mode: PromptCacheSimulationMode,
    pub prompt_cache_route_namespace: Option<String>,
    pub cache_ttl_mode: CacheTtlMode,
    pub prompt_cache_target_read_ratio: f64,
    pub prompt_cache_token_scale: f64,
    pub prompt_cache_max_simulated_input_tokens: i32,
    pub prompt_cache_cap_jitter_min_tokens: i32,
    pub prompt_cache_cap_jitter_max_tokens: i32,
    pub prompt_cache_scale_min_input_tokens: i32,
    pub prompt_cache_creation_control: PromptCacheCreationControlConfig,
    pub prompt_cache_bounds: PromptCacheBounds,
    pub prefix_tool_cache_policy: PrefixToolCachePolicy,
    pub prefix_tool_plus_cache_policy: PrefixToolPlusCachePolicy,
    pub stable_segment_cache_policy: StableSegmentCachePolicy,
    pub cache_hit_shaping_policy: CacheHitShapingPolicy,
}

impl ResolvedShapingPolicy {
    pub fn compile(mut route: ResolvedCacheRoutePolicy, stream: bool) -> Self {
        if !stream && route.policy.reported_usage.skip_non_stream_usage_projection {
            route.policy.cache_type = PromptCacheStrategyType::NoCache;
            route.policy.simulation.enabled = false;
            route.policy.creation_control.enabled = false;
            route.policy.reported_usage.enabled = false;
            route.policy = route.policy.normalized();
            route.namespace = None;
        }
        let policy = route.policy;
        let prompt_cache_simulation_mode = match policy.cache_type {
            PromptCacheStrategyType::CurrentHighCache
            | PromptCacheStrategyType::BoundedHighCache
                if policy.simulation.enabled =>
            {
                PromptCacheSimulationMode::HighCache
            }
            _ => PromptCacheSimulationMode::Disabled,
        };
        Self {
            zero_usage_repair: policy.zero_usage_repair,
            reported_usage: ReportedUsageConfig {
                default: policy.reported_usage,
            },
            prompt_cache_strategy_type: policy.cache_type,
            prompt_cache_simulation_mode,
            prompt_cache_route_namespace: route.namespace,
            cache_ttl_mode: policy.cache_ttl.account,
            prompt_cache_target_read_ratio: policy.simulation.target_read_ratio,
            prompt_cache_token_scale: policy.simulation.token_scale,
            prompt_cache_max_simulated_input_tokens: policy.simulation.max_simulated_input_tokens,
            prompt_cache_cap_jitter_min_tokens: policy.simulation.cap_jitter_min_tokens,
            prompt_cache_cap_jitter_max_tokens: policy.simulation.cap_jitter_max_tokens,
            prompt_cache_scale_min_input_tokens: policy.simulation.scale_min_input_tokens,
            prompt_cache_creation_control: policy.creation_control,
            prompt_cache_bounds: PromptCacheBounds::from_config(
                policy.bounds.max_entries_per_account,
                policy.bounds.max_entries_global,
                policy.bounds.entry_ttl_secs,
                policy.bounds.estimated_bytes_limit,
            ),
            prefix_tool_cache_policy: policy.prefix_tool,
            prefix_tool_plus_cache_policy: policy.prefix_tool_plus,
            stable_segment_cache_policy: policy.stable_segment,
            cache_hit_shaping_policy: policy.hit_shaping,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CompiledShapingPair {
    stream: Arc<ResolvedShapingPolicy>,
    non_stream: Arc<ResolvedShapingPolicy>,
}

impl CompiledShapingPair {
    pub(crate) fn new(route: &ResolvedCacheRoutePolicy) -> Self {
        Self {
            stream: Arc::new(ResolvedShapingPolicy::compile(route.clone(), true)),
            non_stream: Arc::new(ResolvedShapingPolicy::compile(route.clone(), false)),
        }
    }

    pub(crate) fn for_stream(&self, stream: bool) -> Arc<ResolvedShapingPolicy> {
        if stream {
            self.stream.clone()
        } else {
            self.non_stream.clone()
        }
    }
}
