use super::*;

pub(crate) use crate::shaping::projection::ExternalUsageProjectionContext;
pub(crate) use crate::shaping::projection_template::ExternalUsageProjectionTemplate;
use crate::shaping::projection_template::{ProjectionTemplateInput, template_enabled};

pub(super) fn build_context(
    route: &DispatchRequest,
    pool: &Account,
    uplift_percent: u32,
    cost_floor_enabled: bool,
    cost_floor_margin_percent: u32,
    output_uplift_min_tokens: i32,
    output_uplift_percent: u32,
) -> Option<ExternalUsageProjectionContext> {
    if pool.usage_projection_mode != UsageProjectionMode::CurrentPathPolicy {
        return None;
    }
    let cached = route
        .preparation_cache
        .usage_projection_template
        .get_or_init(|| {
            route.preparation_cache.record_usage_projection_build();
            build_template(
                route,
                uplift_percent,
                cost_floor_enabled,
                cost_floor_margin_percent,
                output_uplift_min_tokens,
                output_uplift_percent,
            )
            .map(Arc::new)
        });
    let template = match cached {
        Some(template)
            if template.matches_config(
                uplift_percent,
                cost_floor_enabled,
                cost_floor_margin_percent,
                output_uplift_min_tokens,
                output_uplift_percent,
            ) =>
        {
            template.clone()
        }
        Some(_) => Arc::new(build_template(
            route,
            uplift_percent,
            cost_floor_enabled,
            cost_floor_margin_percent,
            output_uplift_min_tokens,
            output_uplift_percent,
        )?),
        None => return None,
    };
    Some(template.context_for_account(
        pool.usage_projection_mode,
        Some(format!("account:{}", pool.id)),
    ))
}

fn build_template(
    route: &DispatchRequest,
    uplift_percent: u32,
    cost_floor_enabled: bool,
    cost_floor_margin_percent: u32,
    output_uplift_min_tokens: i32,
    output_uplift_percent: u32,
) -> Option<ExternalUsageProjectionTemplate> {
    let stream = route.is_stream();
    if !template_enabled(&route.shaping, stream) {
        return None;
    }
    let reported_usage = route.reported_usage.policy_for_path(&route.ctx.endpoint);
    let projection = external_route_projection_cache(route)?;
    if !projection.provided_typed && projection.model.trim().is_empty() {
        return None;
    }
    let payload = projection.platform_cache.as_ref();
    let model = route
        .resolution
        .upstream_model
        .clone()
        .unwrap_or(projection.model);
    let adapter = route.ctx.adapter;
    let shaping_inputs = adapter.shaping_inputs();
    let capabilities = adapter.usage_capabilities();
    if route.prompt_cache_strategy_type != PromptCacheStrategyType::NoCache
        && !shaping_inputs.qualifies_for_cache_from_cache(
            payload,
            capabilities.requires_explicit_cache_marker
                && reported_usage.strict_cache_eligibility(stream),
            route
                .request_cache()
                .top_level_cache_marker(&route.ctx.facts),
            &model,
        )
    {
        return None;
    }
    let prompt_cache_supported = route
        .services
        .model_capabilities
        .supports_prompt_caching_for_platform(route.ctx.facts.platform, &model)
        .unwrap_or(true);

    let raw_input_tokens = if route.request_input_tokens > 0 {
        route.request_input_tokens
    } else {
        shaping_inputs.input_tokens_from_cache(payload)
    };
    let stable_conversation_id = route
        .stable_conversation_id()
        .or_else(|| shaping_inputs.conversation_id_from_cache(payload));
    let input = ProjectionTemplateInput {
        policy: &route.shaping,
        platform: route.ctx.facts.platform,
        capabilities,
        stream,
        model: model.clone(),
        raw_input_tokens,
        prompt_cache_supported,
        stable_conversation_id,
        min_cacheable_tokens: shaping_inputs.min_cacheable_tokens(&model),
        ignored_keys: shaping_inputs.canonical_ignored_keys(),
        canonicalization_mode: shaping_inputs.canonicalization_mode(),
        implicit_cache_profile: shaping_inputs.implicit_cache_profile(),
        request_cache_ttl: shaping_inputs.request_cache_ttl_from_cache(
            payload,
            route.request_cache().top_level_cache_ttl(&route.ctx.facts),
        ),
        prompt_cache: route.services.prompt_cache.clone(),
        prompt_cache_creation_controller: route.services.prompt_cache_creation_controller.clone(),
        pricing_catalog: route.services.pricing_catalog.clone(),
        uplift_percent,
        cost_floor_enabled,
        cost_floor_margin_percent,
        output_uplift_min_tokens,
        output_uplift_percent,
    };
    crate::shaping::projection_template::build_template(
        input,
        |strategy| shaping_inputs.cache_blocks_from_cache(payload, strategy),
        || shaping_inputs.suppress_first_turn_fallback_read_from_cache(payload),
    )
}
