//! 调度职责：capture。

use super::*;

#[derive(Debug, Clone, Default)]
pub(super) struct ExternalUsageCapture {
    pub(super) platform: crate::platform::Platform,
    pub(super) downstream_chunks: crate::dispatch::chunk_facts::DownstreamChunkMailbox,
    pub(super) request_input_tokens: Option<i32>,
    pub(super) estimated_output_tokens: i32,
    pub(super) downstream_stop_reason: Option<String>,
    pub(super) raw: Option<CacheUsage>,
    pub(super) upstream_usage: UpstreamUsage,
    pub(super) shaped: Option<CacheUsage>,
    pub(super) reported: Option<CacheUsage>,
    pub(super) projected: bool,
    pub(super) usage_estimated: bool,
    pub(super) usage_estimate_reason: Option<String>,
    pub(super) usage_candidate_path: Option<String>,
    pub(super) body_usage_projection_applied: bool,
    pub(super) stream_error_message: Option<String>,
    pub(super) raw_upstream_error: Option<RawUpstreamError>,
    pub(super) stream_response_mode: Option<StreamResponseMode>,
    /// 上游 usage 输入或输出为 0 时的估算修复；账号透传上游 usage 或路由关闭时为 `None`。
    pub(super) zero_usage_repair: Option<zero_usage_repair::ZeroUsageRepairContext>,
    /// 上游实际返回的模型（改写成调用方模型之前）。
    pub(super) upstream_response_model: Option<String>,
    pub(super) debug_stream: ExternalUsageDebugStreamCapture,
    pub(super) wire_debug: ExternalWireDebugCapture,
}

fn merge_external_usage(
    platform: crate::platform::Platform,
    existing: Option<CacheUsage>,
    incoming: CacheUsage,
) -> CacheUsage {
    crate::platform::adapter(platform)
        .usage_codec()
        .merge(existing, incoming)
}

pub(super) fn apply_estimated_usage_capture(
    usage_capture: &mut ExternalUsageCapture,
    estimated: EstimatedExternalUsage,
    reason: &'static str,
) {
    usage_capture.raw = Some(estimated.raw);
    usage_capture.shaped = Some(estimated.shaped);
    usage_capture.reported = Some(estimated.reported);
    usage_capture.projected = estimated.projected;
    usage_capture.usage_estimated = true;
    usage_capture.usage_estimate_reason = Some(reason.to_string());
    usage_capture.request_input_tokens = Some(estimated.request_input_tokens);
    usage_capture.estimated_output_tokens = estimated.raw.output_tokens.max(0);
}

pub(super) fn update_external_usage_capture(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    raw: Option<CacheUsage>,
    shaped: Option<CacheUsage>,
    reported: Option<CacheUsage>,
    projected: bool,
) {
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    let platform = capture.platform;
    if let Some(raw) = raw {
        capture.raw = Some(merge_external_usage(platform, capture.raw, raw));
    }
    if let Some(shaped) = shaped {
        capture.shaped = Some(merge_external_usage(platform, capture.shaped, shaped));
    }
    if let Some(reported) = reported {
        capture.reported = if projected {
            Some(reported)
        } else {
            Some(merge_external_usage(platform, capture.reported, reported))
        };
    }
    if projected {
        capture.projected = true;
    }
}

pub(super) fn update_external_usage_capture_request_input(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    request_input_tokens: Option<i32>,
) {
    let Some(request_input_tokens) = request_input_tokens else {
        return;
    };
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    capture.request_input_tokens = Some(request_input_tokens.max(0));
}

pub(super) fn update_external_usage_capture_stop_reason(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stop_reason: Option<String>,
) {
    let Some(stop_reason) = stop_reason else {
        return;
    };
    let Some(capture) = capture else {
        return;
    };
    capture.lock().downstream_stop_reason = Some(stop_reason);
}

pub(super) fn update_external_usage_capture_output_estimate(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    output_tokens: i32,
) {
    if output_tokens <= 0 {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    capture.estimated_output_tokens = capture
        .estimated_output_tokens
        .saturating_add(output_tokens.max(0));
}

pub(super) fn external_usage_capture_output_estimate(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Option<i32> {
    let output_tokens = capture?.lock().estimated_output_tokens.max(0);
    (output_tokens > 0).then_some(output_tokens)
}
