use super::*;

pub(super) fn should_retry_payload_guard(route: &DispatchRequest, err: &AccountError) -> bool {
    if route.features.payload_guard_retry_config.is_none() {
        return false;
    }
    if err.status != Some(StatusCode::BAD_REQUEST) {
        return false;
    }
    payload_too_long_message(&err.message)
}

pub(super) fn payload_guard_retry_route(route: &DispatchRequest) -> Option<DispatchRequest> {
    let config = route.features.payload_guard_retry_config?;
    let retried = route
        .ctx
        .adapter
        .body_features()
        .payload_guard_retry(&route.effective_raw_body, config)?;
    let mut next = route.clone();
    next.reset_preparation_cache();
    next.effective_raw_body = retried.body;
    next.ctx.facts = next.request_cache().rebind_effective(
        &next.ctx.facts,
        &next.raw_body,
        &next.effective_raw_body,
        crate::platform::request_cache::RequestCacheRebind::DeserializeEffective,
    );
    next.request_input_tokens = next
        .request_cache()
        .provided_input_tokens(&next.ctx.facts)
        .unwrap_or(0);
    next.payload_breakdown = next
        .request_cache()
        .provided_breakdown(&next.ctx.facts, &next.effective_raw_body);
    next.payload_guard_report = Some(retried.report);
    next.features.payload_guard_retry_config = None;
    Some(next)
}

pub(super) fn should_retry_same_pool(config: &AccountsConfig, err: &AccountError) -> bool {
    if !err.retryable {
        return false;
    }
    // These errors should leave the current candidate for this request instead
    // of repeatedly sending to the same pool. They are still treated as
    // recoverable health signals by the pool scheduler.
    if err.auto_disable_reason.is_some() || is_pool_or_model_route_error(err) {
        return false;
    }
    let Some(status) = err.status else {
        return false;
    };
    retry_status_matches(status, &config.same_pool_retry_status_codes())
}

pub(super) fn same_pool_retry_limit(config: &AccountsConfig, err: &AccountError) -> u32 {
    if !should_retry_same_pool(config, err) {
        return 0;
    }
    // Keep same-pool replay bounded to a single retry. More than one retry on the
    // same pool tends to amplify one upstream fault into repeated failures for
    // the same request, while the scheduler-level transient penalty already
    // handles future requests.
    config.same_pool_retry_count.min(1)
}

/// Same as [`same_pool_retry_limit`], but an account may raise its own count
/// through `overrides.samePoolRetryCount`. Upstreams that answer 502 on a
/// fraction of requests need more than the global single replay.
pub(super) fn same_pool_retry_limit_for_pool(
    config: &AccountsConfig,
    pool: &Account,
    err: &AccountError,
) -> u32 {
    if !should_retry_same_pool(config, err) {
        return 0;
    }
    match pool.overrides.same_pool_retry_count {
        Some(count) => count.min(MAX_ACCOUNT_SAME_POOL_RETRY_COUNT),
        None => config.same_pool_retry_count.min(1),
    }
}

/// Upper bound for an account's own replay count, so a bad config cannot turn a
/// persistent upstream fault into a request storm.
const MAX_ACCOUNT_SAME_POOL_RETRY_COUNT: u32 = 3;

pub(super) fn should_retry_cross_pool(config: &AccountsConfig, err: &AccountError) -> bool {
    if !err.retryable {
        return false;
    }
    // Mapping misses and model-unavailable responses are local to the selected
    // pool/model route. Replaying the same pool cannot fix them, but a
    // different eligible pool may still serve the Claude Code model.
    if is_pool_or_model_route_error(err) {
        return true;
    }
    if err.auto_disable_reason.is_some() {
        return true;
    }
    if err.protocol_error.is_some() {
        return config.retry_on_protocol_error;
    }
    let Some(status) = err.status else {
        return config.retry_on_network_error;
    };
    retry_status_matches(status, &config.retry_status_codes())
}

pub(super) fn same_pool_retry_delay(config: &AccountsConfig) -> Option<Duration> {
    let delay_ms = config.same_pool_retry_delay_ms;
    (delay_ms > 0).then(|| Duration::from_millis(delay_ms))
}

fn retry_status_matches(status: StatusCode, configured: &std::collections::BTreeSet<u16>) -> bool {
    let code = status.as_u16();
    configured.contains(&code) || (status.is_server_error() && configured.contains(&500))
}

fn is_pool_or_model_route_error(err: &AccountError) -> bool {
    if err.cooldown.as_ref().is_some_and(|(_, reason)| {
        matches!(reason.as_str(), "model_mapping_miss" | "model_unavailable")
    }) {
        return true;
    }

    // Model-unavailable cooldown can be disabled. The classifier emits this
    // exact safe message in that mode, so preserve cross-pool behavior without
    // broad keyword matching.
    err.message.trim() == "external upstream model is unavailable"
}

pub(super) fn payload_too_long_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context window is full")
        || lower.contains("input is too long")
        || lower.contains("prompt is too long")
        || lower.contains("content_length_exceeds_threshold")
        || lower.contains("request payload is too large")
        || lower.contains("payload is too large")
        || lower.contains("request body is too large")
        || lower.contains("content length exceeded")
}
