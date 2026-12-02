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
    Ok(PreparedExternalRequest {
        body,
        outbound_model,
    })
}
