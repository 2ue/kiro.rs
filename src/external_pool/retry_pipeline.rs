use super::*;

// Automatic failover can otherwise visit every pool again on each fresh request.
// Skip replays on a failing target and alternatives with the same failure.
// The first dispatch remains a recovery probe, even during a total outage.
const FAILURE_THRESHOLD: u8 = 3;
const RETRY_BACKOFF: Duration = Duration::from_secs(2);
const FAILURE_WINDOW: Duration =
    Duration::from_secs(EXTERNAL_POOL_TRANSIENT_FAILURE_WINDOW_SECS as u64);

#[derive(Hash, PartialEq, Eq)]
struct RetryTarget {
    endpoint: String,
    model: String,
    upstream: Option<String>,
    stream: bool,
    pool: u64,
    revision: u64,
}

impl RetryTarget {
    fn new(route: &ExternalRouteRequest, pool: &ExternalPool) -> Self {
        Self {
            endpoint: route.endpoint.clone(),
            model: route.requested_model(),
            upstream: route.upstream_model.clone(),
            stream: route.is_stream(),
            pool: pool.id,
            revision: pool.revision,
        }
    }
}

struct Failures {
    kind: String,
    count: u8,
    first: Instant,
    latest: Instant,
}

impl Failures {
    fn backs_off(&self, kind: &str, now: Instant) -> bool {
        self.kind == kind
            && self.count >= FAILURE_THRESHOLD
            && now.saturating_duration_since(self.first) < FAILURE_WINDOW
            && now.saturating_duration_since(self.latest) < RETRY_BACKOFF
    }
}

#[derive(Default)]
pub(super) struct AutomaticFailover {
    recent: HashMap<RetryTarget, Failures>,
}

impl AutomaticFailover {
    pub(super) fn clear_pool(&mut self, id: u64) {
        self.recent.retain(|key, _| key.pool != id);
    }

    pub(super) fn success(&mut self, route: &ExternalRouteRequest, pool: &ExternalPool) {
        self.recent.remove(&RetryTarget::new(route, pool));
    }

    pub(super) fn skip_replay(
        &self,
        route: &ExternalRouteRequest,
        pool: &ExternalPool,
        kind: &str,
        now: Instant,
    ) -> bool {
        self.recent
            .get(&RetryTarget::new(route, pool))
            .is_some_and(|entry| entry.backs_off(kind, now))
    }

    pub(super) fn record_failure(
        &mut self,
        route: &ExternalRouteRequest,
        failed: &ExternalPool,
        kind: &str,
        now: Instant,
    ) {
        if !matches!(
            kind,
            "rate_limit" | "server_error" | "protocol_error" | "network_error"
        ) {
            self.recent.remove(&RetryTarget::new(route, failed));
            return;
        }
        let key = RetryTarget::new(route, failed);
        if key.model == "unknown"
            || key.endpoint.len() + key.model.len() + key.upstream.as_ref().map_or(0, String::len)
                > 1024
        {
            return;
        }
        // Bound per-process hints even with arbitrary client-supplied model names.
        if self.recent.len() >= 4096 {
            self.recent
                .retain(|_, entry| now.saturating_duration_since(entry.first) < FAILURE_WINDOW);
            if self.recent.len() >= 4096 {
                self.recent.clear();
            }
        }
        let initial = || Failures {
            kind: kind.to_owned(),
            count: 0,
            first: now,
            latest: now,
        };
        let failures = self.recent.entry(key).or_insert_with(initial);
        if failures.kind != kind || now.saturating_duration_since(failures.first) >= FAILURE_WINDOW
        {
            *failures = initial();
        }
        failures.count = failures.count.saturating_add(1);
        failures.latest = now;
    }

    pub(super) fn retry_exclusions<'a>(
        &self,
        route: &ExternalRouteRequest,
        failed: &ExternalPool,
        kind: &str,
        pools: &[ExternalPool],
        excluded: &'a HashSet<u64>,
        now: Instant,
    ) -> std::borrow::Cow<'a, HashSet<u64>> {
        // Recompute on each selection: a queued request may outlive the backoff.
        let mut result = std::borrow::Cow::Borrowed(excluded);
        let mut key = RetryTarget::new(route, failed);
        if !self
            .recent
            .get(&key)
            .is_some_and(|entry| entry.backs_off(kind, now))
        {
            return result;
        }
        for pool in pools
            .iter()
            .filter(|pool| pool.enabled && !excluded.contains(&pool.id))
        {
            key.pool = pool.id;
            key.revision = pool.revision;
            if self
                .recent
                .get(&key)
                .is_some_and(|other| other.backs_off(kind, now))
            {
                result.to_mut().insert(pool.id);
            }
        }
        result
    }
}

pub(super) fn should_retry_payload_guard(
    route: &ExternalRouteRequest,
    err: &ExternalPoolError,
) -> bool {
    if route.payload_guard_retry_config.is_none() {
        return false;
    }
    if err.status != Some(StatusCode::BAD_REQUEST) {
        return false;
    }
    payload_too_long_message(&err.message)
}

pub(super) fn payload_guard_retry_route(
    route: &ExternalRouteRequest,
) -> Option<ExternalRouteRequest> {
    let config = route.payload_guard_retry_config?;
    let mut payload = route.payload.clone()?;
    let (body, report) = match guard_anthropic_messages_request_reusing_body(
        &mut payload,
        config,
        &route.raw_body,
    ) {
        Ok(result) => result,
        Err(err) => {
            tracing::warn!(
                request_id = %route.request_id,
                error = %err,
                "external pool payload guard retry failed to build trimmed request"
            );
            return None;
        }
    };
    let breakdown = breakdown_anthropic_messages_request(&payload, body.len());
    let request_input_tokens = count_external_route_input_tokens(&payload);
    let mut next = route.clone();
    next.reset_preparation_cache();
    next.raw_body = body;
    next.payload = Some(payload);
    next.request_input_tokens = request_input_tokens;
    next.body_mode_filter = Some(ExternalPoolRequestBodyMode::Normalized);
    next.payload_breakdown = Some(breakdown);
    next.payload_guard_report = Some(report);
    next.payload_guard_retry_config = None;
    Some(next)
}

pub(super) fn should_retry_same_pool(
    config: &ExternalPoolsConfig,
    err: &ExternalPoolError,
) -> bool {
    if !err.retryable {
        return false;
    }
    if matches!(
        err.protocol_error,
        Some(
            EXTERNAL_STREAM_PRE_OUTPUT_ERROR_EVENT
                | EXTERNAL_SUCCESS_ERROR_ENVELOPE
                | "stream_pre_output_first_output_timeout"
                | "stream_pre_output_idle_timeout"
                | "stream_pre_output_read_error"
                | "response_timeout"
        )
    ) {
        // Transport errors and errors embedded in HTTP 200 follow their own retry switches.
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

pub(super) fn same_pool_retry_limit(config: &ExternalPoolsConfig, err: &ExternalPoolError) -> u32 {
    if !should_retry_same_pool(config, err) {
        return 0;
    }
    // Keep same-pool replay bounded to a single retry. More than one retry on the
    // same pool tends to amplify one upstream fault into repeated failures for
    // the same request, while the scheduler-level transient penalty already
    // handles future requests.
    config.external_pool_same_pool_retry_count.min(1)
}

pub(super) fn should_retry_cross_pool(
    config: &ExternalPoolsConfig,
    err: &ExternalPoolError,
) -> bool {
    // A single downstream channel can explicitly report that its account pool
    // is exhausted. Skip same-pool replay, but still let another configured
    // channel handle the request before exposing the terminal marker.
    if err.protocol_error == Some(EXTERNAL_UPSTREAM_RETRY_VETO_REASON) {
        return retry_status_matches(
            StatusCode::SERVICE_UNAVAILABLE,
            &config.retry_status_codes(),
        );
    }
    if !err.retryable {
        return false;
    }
    // An error inside a successful response still follows the protocol retry switch.
    if matches!(
        err.protocol_error,
        Some(EXTERNAL_STREAM_PRE_OUTPUT_ERROR_EVENT | EXTERNAL_SUCCESS_ERROR_ENVELOPE)
    ) {
        return config.external_pool_retry_on_protocol_error;
    }
    if matches!(
        err.protocol_error,
        Some(
            "stream_pre_output_first_output_timeout"
                | "stream_pre_output_idle_timeout"
                | "stream_pre_output_read_error"
                | "response_timeout"
        )
    ) {
        return config.external_pool_retry_on_network_error;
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
        return config.external_pool_retry_on_protocol_error;
    }
    let Some(status) = err.status else {
        return config.external_pool_retry_on_network_error;
    };
    retry_status_matches(status, &config.retry_status_codes())
}

pub(super) fn same_pool_retry_delay(config: &ExternalPoolsConfig) -> Option<Duration> {
    let delay_ms = config.external_pool_same_pool_retry_delay_ms;
    (delay_ms > 0).then(|| Duration::from_millis(delay_ms))
}

fn retry_status_matches(status: StatusCode, configured: &std::collections::BTreeSet<u16>) -> bool {
    let code = status.as_u16();
    configured.contains(&code) || (status.is_server_error() && configured.contains(&500))
}

fn is_pool_or_model_route_error(err: &ExternalPoolError) -> bool {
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
