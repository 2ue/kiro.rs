use super::{model_pipeline, *};

pub(super) struct PreparedExternalRequest {
    pub(super) body: Bytes,
    pub(super) outbound_model: Option<String>,
}

#[allow(clippy::result_large_err)]
pub(super) fn prepare_request(
    route: &DispatchRequest,
    pool: &Account,
) -> Result<PreparedExternalRequest, AccountError> {
    let model = route
        .request_cache()
        .effective_raw_model(&route.ctx.facts, &route.effective_raw_body);
    let routing = route.request_cache().routing(&route.ctx.facts);
    let requested_model = model.as_deref().or(routing.model_hint);
    let outbound_model = model_pipeline::outbound_model_for_raw(route, pool, requested_model)?;
    let body = route.ctx.adapter.upstream_request().prepare_body(
        &route.effective_raw_body,
        requested_model,
        outbound_model.as_deref(),
    )?;
    // A no-cache route must not let the upstream cache either: the marker is dropped from the
    // body so the upstream sees a plain request and reports no cache usage.
    let body =
        if route.prompt_cache_strategy_type == crate::config::PromptCacheStrategyType::NoCache {
            strip_cache_control(body)
        } else {
            body
        };
    Ok(PreparedExternalRequest {
        body,
        outbound_model,
    })
}

/// Drop every `cache_control` marker from an upstream request body.
fn strip_cache_control(body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return body;
    };
    if !strip_cache_control_from_value(&mut value) {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

fn strip_cache_control_from_value(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            let mut removed = map.remove("cache_control").is_some();
            for nested in map.values_mut() {
                removed |= strip_cache_control_from_value(nested);
            }
            removed
        }
        serde_json::Value::Array(items) => {
            let mut removed = false;
            for item in items {
                removed |= strip_cache_control_from_value(item);
            }
            removed
        }
        _ => false,
    }
}
