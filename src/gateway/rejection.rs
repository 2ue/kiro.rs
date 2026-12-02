//! 入口拒绝用量记录。

use crate::gateway::admission::{RequestRejectionAttribution, RequestRejectionReason};
use crate::usage::RequestRejectionUsageContext;
use axum::response::Response;
use serde_json::Value;

pub(crate) fn record_pre_usage_rejection(
    attribution: Option<&RequestRejectionAttribution>,
    reason: RequestRejectionReason,
    endpoint: &str,
    response: &Response,
) {
    record_pre_usage_rejection_with_metadata_and_context(
        attribution,
        reason,
        endpoint,
        response,
        None,
        None,
    );
}

pub(super) fn record_pre_usage_rejection_with_metadata_and_context(
    attribution: Option<&RequestRejectionAttribution>,
    reason: RequestRejectionReason,
    endpoint: &str,
    response: &Response,
    extra_metadata: Option<Value>,
    request_context: Option<RequestRejectionUsageContext>,
) {
    let Some(attribution) = attribution else {
        return;
    };
    let Some(request_id) = response
        .headers()
        .get("request-id")
        .and_then(|value| value.to_str().ok())
    else {
        return;
    };
    attribution.record_with_metadata_and_context(
        reason,
        "handler_preflight",
        response.status(),
        request_id,
        endpoint,
        extra_metadata,
        request_context,
    );
}
