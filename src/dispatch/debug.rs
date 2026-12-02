//! 调度职责：debug。

use super::*;

const ACCOUNT_USAGE_DEBUG_DEFAULT_DIR: &str = "/tmp/claude-pool/account-usage-debug";

const ACCOUNT_USAGE_DEBUG_DEFAULT_MAX_BODY_BYTES: usize = 8 * 1024;

const ACCOUNT_USAGE_DEBUG_MAX_BODY_BYTES: usize = 1024 * 1024;

const ACCOUNT_USAGE_DEBUG_DEFAULT_MAX_FILES: u64 = 1_000;

const ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT: usize = 20;

const ACCOUNT_USAGE_DEBUG_EVENT_SAMPLE_BYTES: usize = 2 * 1024;

static ACCOUNT_USAGE_DEBUG_WRITE_COUNT: AtomicU64 = AtomicU64::new(0);

const ACCOUNT_WIRE_DEBUG_DEFAULT_DIR: &str = "/tmp/claude-pool/account-wire-debug";

const ACCOUNT_WIRE_DEBUG_DEFAULT_MAX_BODY_BYTES: usize = 8 * 1024;

const ACCOUNT_WIRE_DEBUG_MAX_BODY_BYTES: usize = 1024 * 1024;

const ACCOUNT_WIRE_DEBUG_DEFAULT_MAX_FILES: u64 = 1_000;

const ACCOUNT_WIRE_DEBUG_USAGE_SAMPLE_LIMIT: usize = 20;

const ACCOUNT_WIRE_DEBUG_EVENT_SAMPLE_BYTES: usize = 2 * 1024;

static ACCOUNT_WIRE_DEBUG_WRITE_COUNT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExternalUsageDebugStreamCapture {
    pub(super) events_seen: u64,
    data_lines_seen: u64,
    done_events_seen: u64,
    pub(super) json_parse_errors: u64,
    pub(super) usage_events_seen: u64,
    raw_stream_bytes_seen: u64,
    pub(super) raw_stream_preview_base64: String,
    raw_stream_preview_utf8: String,
    raw_stream_preview_truncated: bool,
    event_types: BTreeMap<String, u64>,
    pub(super) usage_paths: BTreeMap<String, u64>,
    pub(super) raw_usage_event_samples: Vec<ExternalUsageDebugRawEventSample>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExternalUsageDebugRawEventSample {
    pub(super) event: Option<String>,
    payload_type: Option<String>,
    pub(super) raw_event_utf8: String,
    raw_event_base64: String,
    raw_event_truncated: bool,
    pub(super) usage_candidates: Vec<ExternalUsageDebugUsageCandidate>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExternalWireDebugCapture {
    pub(super) raw_upstream_stream: ExternalWireDebugSseCapture,
    pub(super) processed_downstream_stream: ExternalWireDebugSseCapture,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExternalWireDebugSseCapture {
    chunks_seen: u64,
    empty_outputs_seen: u64,
    pub(super) events_seen: u64,
    data_lines_seen: u64,
    done_events_seen: u64,
    pub(super) json_parse_errors: u64,
    pub(super) usage_events_seen: u64,
    bytes_seen: u64,
    preview_base64: String,
    pub(super) preview_utf8: String,
    preview_truncated: bool,
    event_types: BTreeMap<String, u64>,
    pub(super) usage_paths: BTreeMap<String, u64>,
    usage_event_samples: Vec<ExternalUsageDebugRawEventSample>,
    pub(super) semantic: ExternalWireDebugSseSemanticSummary,
}

pub(super) fn usage_debug_enabled(config: &AccountsConfig) -> bool {
    config.usage_debug_enabled && config.usage_debug_max_files > 0
}

fn usage_debug_dir(config: &AccountsConfig) -> PathBuf {
    let configured = config.usage_debug_dir.trim();
    if configured.is_empty() {
        PathBuf::from(ACCOUNT_USAGE_DEBUG_DEFAULT_DIR)
    } else {
        PathBuf::from(configured)
    }
}

pub(super) fn usage_debug_max_body_bytes(config: &AccountsConfig) -> usize {
    let configured = config.usage_debug_max_body_bytes as usize;
    if configured == 0 {
        ACCOUNT_USAGE_DEBUG_DEFAULT_MAX_BODY_BYTES
    } else {
        configured.min(ACCOUNT_USAGE_DEBUG_MAX_BODY_BYTES)
    }
}

fn usage_debug_max_files(config: &AccountsConfig) -> u64 {
    let configured = config.usage_debug_max_files as u64;
    if configured == 0 {
        ACCOUNT_USAGE_DEBUG_DEFAULT_MAX_FILES
    } else {
        configured
    }
}

pub(super) fn wire_debug_enabled(config: &AccountsConfig) -> bool {
    config.wire_debug_enabled && config.wire_debug_max_files > 0
}

fn wire_debug_dir(config: &AccountsConfig) -> PathBuf {
    let configured = config.wire_debug_dir.trim();
    if configured.is_empty() {
        PathBuf::from(ACCOUNT_WIRE_DEBUG_DEFAULT_DIR)
    } else {
        PathBuf::from(configured)
    }
}

pub(super) fn wire_debug_max_body_bytes(config: &AccountsConfig) -> usize {
    let configured = config.wire_debug_max_body_bytes as usize;
    if configured == 0 {
        ACCOUNT_WIRE_DEBUG_DEFAULT_MAX_BODY_BYTES
    } else {
        configured.min(ACCOUNT_WIRE_DEBUG_MAX_BODY_BYTES)
    }
}

fn wire_debug_max_files(config: &AccountsConfig) -> u64 {
    let configured = config.wire_debug_max_files as u64;
    if configured == 0 {
        ACCOUNT_WIRE_DEBUG_DEFAULT_MAX_FILES
    } else {
        configured
    }
}

fn spawn_account_usage_debug_write(
    config: &AccountsConfig,
    route: &DispatchRequest,
    stage: &'static str,
    payload: serde_json::Value,
) {
    if !usage_debug_enabled(config) {
        return;
    }
    let max_files = usage_debug_max_files(config);
    let sequence = ACCOUNT_USAGE_DEBUG_WRITE_COUNT.fetch_add(1, Ordering::Relaxed);
    if sequence >= max_files {
        if sequence == max_files {
            tracing::warn!(
                request_id = %route.ctx.request_id,
                max_files,
                "account usage debug file limit reached"
            );
        }
        return;
    }
    let dir = usage_debug_dir(config);
    let request_id = sanitize_usage_debug_filename_part(&route.ctx.request_id);
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    let file_name = format!("{timestamp}-{request_id}-{sequence:06}-{stage}.json");
    let path = dir.join(file_name);
    let request_id_for_log = route.ctx.request_id.clone();
    tokio::spawn(async move {
        let result = async {
            tokio::fs::create_dir_all(&dir).await?;
            let body = serde_json::to_vec_pretty(&payload)
                .map_err(|err| std::io::Error::other(err.to_string()))?;
            tokio::fs::write(&path, body).await
        }
        .await;
        if let Err(err) = result {
            tracing::warn!(
                request_id = %request_id_for_log,
                path = %path.display(),
                error = %err,
                "account usage debug write failed"
            );
        }
    });
}

fn spawn_account_wire_debug_write(
    config: &AccountsConfig,
    route: &DispatchRequest,
    stage: &'static str,
    payload: serde_json::Value,
) {
    spawn_account_wire_debug_write_with_id(config, &route.ctx.request_id, stage, payload);
}

fn spawn_account_wire_debug_write_with_id(
    config: &AccountsConfig,
    request_id: &str,
    stage: &'static str,
    payload: serde_json::Value,
) {
    if !wire_debug_enabled(config) {
        return;
    }
    let max_files = wire_debug_max_files(config);
    let sequence = ACCOUNT_WIRE_DEBUG_WRITE_COUNT.fetch_add(1, Ordering::Relaxed);
    if sequence >= max_files {
        if sequence == max_files {
            tracing::warn!(
                request_id = %request_id,
                max_files,
                "account wire debug file limit reached"
            );
        }
        return;
    }
    let dir = wire_debug_dir(config);
    let request_id_part = sanitize_usage_debug_filename_part(request_id);
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    let file_name = format!("{timestamp}-{request_id_part}-{sequence:06}-{stage}.json");
    let path = dir.join(file_name);
    let request_id_for_log = request_id.to_string();
    tokio::spawn(async move {
        let result = async {
            tokio::fs::create_dir_all(&dir).await?;
            let body = serde_json::to_vec_pretty(&payload)
                .map_err(|err| std::io::Error::other(err.to_string()))?;
            tokio::fs::write(&path, body).await
        }
        .await;
        if let Err(err) = result {
            tracing::warn!(
                request_id = %request_id_for_log,
                path = %path.display(),
                error = %err,
                "account wire debug write failed"
            );
        }
    });
}

fn sanitize_usage_debug_filename_part(value: &str) -> String {
    let mut out = String::with_capacity(value.len().min(64));
    for ch in value.chars().take(80) {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "request".to_string()
    } else {
        out
    }
}

fn account_usage_debug_route_context(
    route: &DispatchRequest,
    pool: &Account,
    outbound_model: Option<&str>,
) -> serde_json::Value {
    json!({
        "requestId": route.ctx.request_id.as_str(),
        "errorId": route.ctx.error_id.as_str(),
        "createdAt": Utc::now().to_rfc3339(),
        "endpoint": route.ctx.endpoint.as_str(),
        "stream": route.is_stream(),
        "requestedModel": route.requested_model(),
        "requestedMaxTokens": route.requested_max_tokens(),
        "upstreamModel": route.resolution.upstream_model.as_deref(),
        "externalOutboundModel": outbound_model,
        "conversationId": route.stable_conversation_id(),
        "requestApiKeyId": route.ctx.request_api_key_id.as_deref(),
        "routeSubtype": route.route_subtype,

        "requestInputTokens": route.request_input_tokens,
        "account": {
            "id": pool.id,
            "name": pool.name.as_str(),
            "usageProjectionMode": pool.usage_projection_mode.as_str(),
        },
    })
}

fn account_usage_debug_bytes(value: &[u8], max_bytes: usize) -> serde_json::Value {
    let capped = value.len().min(max_bytes);
    let preview = &value[..capped];
    let mut hasher = Sha256::new();
    hasher.update(value);
    json!({
        "bytes": value.len(),
        "sha256": hex::encode(hasher.finalize()),
        "previewBytes": capped,
        "previewTruncated": value.len() > capped,
        "previewUtf8": String::from_utf8_lossy(preview),
        "previewBase64": BASE64_STANDARD.encode(preview),
    })
}

pub(super) fn account_usage_debug_cache_usage(
    value: Option<CacheUsage>,
) -> Option<serde_json::Value> {
    value.map(|usage| usage.to_anthropic_usage_json())
}

fn account_usage_debug_capture(capture: &ExternalUsageCapture) -> serde_json::Value {
    json!({
        "requestInputTokens": capture.request_input_tokens,
        "estimatedOutputTokens": capture.estimated_output_tokens,
        "downstreamStopReason": capture.downstream_stop_reason.as_deref(),
        "rawUsage": account_usage_debug_cache_usage(capture.raw),
        "shapedUsage": account_usage_debug_cache_usage(capture.shaped),
        "reportedUsage": account_usage_debug_cache_usage(capture.reported),
        "projected": capture.projected,
        "usageEstimated": capture.usage_estimated,
        "usageEstimateReason": capture.usage_estimate_reason.as_deref(),
        "usageCandidatePath": capture.usage_candidate_path.as_deref(),
        "bodyUsageProjectionApplied": capture.body_usage_projection_applied,
        "streamErrorMessage": capture.stream_error_message.as_deref(),
        "streamResponseMode": capture.stream_response_mode.map(|mode| mode.as_str()),
    })
}

fn account_usage_debug_header_context(headers: &HeaderMap) -> serde_json::Value {
    json!({
        "contentType": headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
        "anthropicRequestId": headers
            .get("request-id")
            .or_else(|| headers.get("x-request-id"))
            .or_else(|| headers.get("anthropic-request-id"))
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
    })
}

fn account_wire_debug_route_context(
    route: &DispatchRequest,
    pool: &Account,
    config: &AccountsConfig,
    outbound_model: Option<&str>,
) -> serde_json::Value {
    let effective_stream_response_mode = effective_account_stream_response_mode(pool, config);
    let stream_response_mode_source = if pool.stream_response_mode.is_some() {
        "pool"
    } else {
        "global"
    };
    json!({
        "requestId": route.ctx.request_id.as_str(),
        "errorId": route.ctx.error_id.as_str(),
        "createdAt": Utc::now().to_rfc3339(),
        "endpoint": route.ctx.endpoint.as_str(),
        "stream": route.is_stream(),
        "requestedModel": route.requested_model(),
        "requestedMaxTokens": route.requested_max_tokens(),
        "upstreamModel": route.resolution.upstream_model.as_deref(),
        "externalOutboundModel": outbound_model,
        "conversationId": route.stable_conversation_id(),
        "requestApiKeyId": route.ctx.request_api_key_id.as_deref(),
        "routeSubtype": route.route_subtype,

        "requestInputTokens": route.request_input_tokens,
        "account": {
            "id": pool.id,
            "name": pool.name.as_str(),
            "usageProjectionMode": pool.usage_projection_mode.as_str(),
            "streamResponseMode": effective_stream_response_mode.as_str(),
            "streamResponseModeSource": stream_response_mode_source,
            "preOutputStreamRetryMode": pool.pre_output_stream_retry_mode.as_str(),
            "effectivePreOutputStreamRetryEnabled": effective_account_pre_output_stream_retry_enabled(pool, config),
            "modelMappingMode": pool.model_mapping_mode.as_str(),
            "modelMappingRequireMatch": pool.model_mapping_require_match,
        },
    })
}

fn account_wire_debug_request_snapshots(
    route: &DispatchRequest,
    max_bytes: usize,
) -> serde_json::Value {
    json!({
        "effectiveRawBody": {
            "body": account_wire_debug_bytes(&route.effective_raw_body, max_bytes),
            "summary": account_wire_debug_request_summary_with_adapter(route.ctx.adapter, &route.effective_raw_body),
        },
        "workingRawBody": {
            "body": account_wire_debug_bytes(&route.raw_body, max_bytes),
            "summary": account_wire_debug_request_summary_with_adapter(route.ctx.adapter, &route.raw_body),
            "differsFromEffectiveRawBody": route.raw_body.as_ref() != route.effective_raw_body.as_ref(),
        },
    })
}

fn account_wire_debug_bytes(value: &[u8], max_bytes: usize) -> serde_json::Value {
    let capped = value.len().min(max_bytes);
    let preview = &value[..capped];
    let mut hasher = Sha256::new();
    hasher.update(value);
    json!({
        "bytes": value.len(),
        "sha256": hex::encode(hasher.finalize()),
        "previewBytes": capped,
        "previewTruncated": value.len() > capped,
        "previewUtf8": String::from_utf8_lossy(preview),
        "previewBase64": BASE64_STANDARD.encode(preview),
    })
}

#[cfg(test)]
pub(super) fn account_wire_debug_request_summary(body: &[u8]) -> serde_json::Value {
    account_wire_debug_request_summary_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        body,
    )
}

fn account_wire_debug_request_summary_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    body: &[u8],
) -> serde_json::Value {
    adapter
        .debug_summarizer()
        .request_summary(&Bytes::copy_from_slice(body))
}

fn account_wire_debug_response_summary_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    body: &[u8],
) -> serde_json::Value {
    adapter.debug_summarizer().response_bytes_summary(body)
}

pub(super) struct ExternalUsageDebugNonStreamRecordContext<'a> {
    pub(super) config: &'a AccountsConfig,
    pub(super) route: &'a DispatchRequest,
    pub(super) pool: &'a Account,
    pub(super) outbound_model: Option<&'a str>,
    pub(super) status: StatusCode,
    pub(super) response_headers: &'a HeaderMap,
    pub(super) outbound_body: &'a Bytes,
    pub(super) upstream_body: &'a Bytes,
    pub(super) projected: &'a ProjectedNonStreamBody,
}

pub(super) fn account_usage_debug_non_stream_record(
    ctx: ExternalUsageDebugNonStreamRecordContext<'_>,
) {
    let ExternalUsageDebugNonStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_headers,
        outbound_body,
        upstream_body,
        projected,
    } = ctx;
    if !usage_debug_enabled(config) {
        return;
    }
    let max_bytes = usage_debug_max_body_bytes(config);
    let raw_json = serde_json::from_slice::<serde_json::Value>(upstream_body).ok();
    let payload = json!({
        "kind": "account_usage_debug",
        "stage": "non_stream_success",
        "route": account_usage_debug_route_context(route, pool, outbound_model),
        "upstream": {
            "status": status.as_u16(),
            "headers": account_usage_debug_header_context(response_headers),
            "body": account_usage_debug_bytes(upstream_body, max_bytes),
            "rawUsageCandidates": raw_json
                .as_ref()
                .map(|value| collect_account_usage_debug_candidates_with_adapter(route.ctx.adapter, value))
                .unwrap_or_default(),
        },
        "outboundRequest": {
            "body": account_usage_debug_bytes(outbound_body, max_bytes),
        },
        "accountProcessing": {
            "usageCapture": account_usage_debug_capture(&projected.usage_capture),
            "protocolContamination": projected.protocol_contamination,
            "downstreamBodyChanged": projected.body.as_ref() != upstream_body.as_ref(),
            "downstreamBody": account_usage_debug_bytes(&projected.body, max_bytes),
        },
    });
    spawn_account_usage_debug_write(config, route, "non-stream", payload);
}

pub(super) fn account_wire_debug_non_stream_record(
    ctx: ExternalUsageDebugNonStreamRecordContext<'_>,
) {
    let ExternalUsageDebugNonStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_headers,
        outbound_body,
        upstream_body,
        projected,
    } = ctx;
    if !wire_debug_enabled(config) {
        return;
    }
    let max_bytes = wire_debug_max_body_bytes(config);
    let upstream_json = serde_json::from_slice::<serde_json::Value>(upstream_body).ok();
    let downstream_json = serde_json::from_slice::<serde_json::Value>(&projected.body).ok();
    let payload = json!({
        "kind": "account_wire_debug",
        "stage": "non_stream_final",
        "route": account_wire_debug_route_context(route, pool, config, outbound_model),
        "inboundRequest": account_wire_debug_request_snapshots(route, max_bytes),
        "outboundRequest": {
            "body": account_wire_debug_bytes(outbound_body, max_bytes),
            "summary": account_wire_debug_request_summary_with_adapter(route.ctx.adapter, outbound_body),
            "differsFromEffectiveRawBody": outbound_body.as_ref() != route.effective_raw_body.as_ref(),
        },
        "upstream": {
            "status": status.as_u16(),
            "headers": account_usage_debug_header_context(response_headers),
            "body": account_wire_debug_bytes(upstream_body, max_bytes),
            "summary": account_wire_debug_response_summary_with_adapter(route.ctx.adapter, upstream_body),
            "usageCandidates": upstream_json
                .as_ref()
                .map(|value| collect_account_usage_debug_candidates_with_adapter(route.ctx.adapter, value))
                .unwrap_or_default(),
        },
        "processing": {
            "usageCapture": account_usage_debug_capture(&projected.usage_capture),
            "protocolContamination": projected.protocol_contamination,
            "downstreamBodyChanged": projected.body.as_ref() != upstream_body.as_ref(),
        },
        "downstream": {
            "body": account_wire_debug_bytes(&projected.body, max_bytes),
            "summary": account_wire_debug_response_summary_with_adapter(route.ctx.adapter, &projected.body),
            "usageCandidates": downstream_json
                .as_ref()
                .map(|value| collect_account_usage_debug_candidates_with_adapter(route.ctx.adapter, value))
                .unwrap_or_default(),
        },
    });
    spawn_account_wire_debug_write(config, route, "non-stream", payload);
}

pub(super) struct ExternalUsageDebugStreamRecordContext<'a> {
    pub(super) config: &'a AccountsConfig,
    pub(super) route: &'a DispatchRequest,
    pub(super) pool: &'a Account,
    pub(super) outbound_model: Option<&'a str>,
    pub(super) status: UsageRecordStatus,
    pub(super) response_status: StatusCode,
    pub(super) response_content_type: Option<&'a str>,
    pub(super) outbound_body: &'a Bytes,
    pub(super) capture: Option<&'a Arc<SyncMutex<ExternalUsageCapture>>>,
    pub(super) billing: Option<&'a AccountBilling>,
    pub(super) estimated_output_tokens: i32,
    pub(super) terminal_message: Option<&'a str>,
}

pub(super) fn account_usage_debug_stream_record(ctx: ExternalUsageDebugStreamRecordContext<'_>) {
    let ExternalUsageDebugStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_status,
        response_content_type,
        outbound_body,
        capture,
        billing,
        estimated_output_tokens,
        terminal_message,
    } = ctx;
    if !usage_debug_enabled(config) {
        return;
    }
    let max_bytes = usage_debug_max_body_bytes(config);
    let capture_snapshot = capture.map(|capture| capture.lock().clone());
    let payload = json!({
        "kind": "account_usage_debug",
        "stage": "stream_final",
        "route": account_usage_debug_route_context(route, pool, outbound_model),
        "upstream": {
            "status": response_status.as_u16(),
            "headers": {
                "contentType": response_content_type.unwrap_or_default(),
            },
            "rawStream": capture_snapshot
                .as_ref()
                .map(|capture| &capture.debug_stream),
        },
        "outboundRequest": {
            "body": account_usage_debug_bytes(outbound_body, max_bytes),
        },
        "accountProcessing": {
            "terminalStatus": status,
            "terminalMessage": terminal_message,
            "estimatedOutputTokensFromForwardedStream": estimated_output_tokens,
            "usageCapture": capture_snapshot
                .as_ref()
                .map(account_usage_debug_capture),
            "billing": billing.map(|billing| {
                json!({
                    "rawUsage": billing.raw_usage,
                    "shapedUsage": billing.shaped_usage,
                    "reportedUsage": billing.reported_usage,
                    "usageEstimated": billing.usage_estimated,
                    "usageEstimateReason": billing.usage_estimate_reason.as_deref(),
                    "usageCandidatePath": billing.usage_candidate_path.as_deref(),
                    "usageProjectionApplied": billing.usage_projection_applied,
                    "bodyUsageProjectionApplied": billing.body_usage_projection_applied,
                })
            }),
        },
    });
    spawn_account_usage_debug_write(config, route, "stream", payload);
}

pub(super) fn account_wire_debug_stream_record(ctx: ExternalUsageDebugStreamRecordContext<'_>) {
    let ExternalUsageDebugStreamRecordContext {
        config,
        route,
        pool,
        outbound_model,
        status,
        response_status,
        response_content_type,
        outbound_body,
        capture,
        billing,
        estimated_output_tokens,
        terminal_message,
    } = ctx;
    if !wire_debug_enabled(config) {
        return;
    }
    let max_bytes = wire_debug_max_body_bytes(config);
    let capture_snapshot = capture.map(|capture| capture.lock().clone());
    let payload = json!({
        "kind": "account_wire_debug",
        "stage": "stream_final",
        "route": account_wire_debug_route_context(route, pool, config, outbound_model),
        "inboundRequest": account_wire_debug_request_snapshots(route, max_bytes),
        "outboundRequest": {
            "body": account_wire_debug_bytes(outbound_body, max_bytes),
            "summary": account_wire_debug_request_summary_with_adapter(route.ctx.adapter, outbound_body),
            "differsFromEffectiveRawBody": outbound_body.as_ref() != route.effective_raw_body.as_ref(),
        },
        "upstream": {
            "status": response_status.as_u16(),
            "headers": {
                "contentType": response_content_type.unwrap_or_default(),
            },
            "rawStream": capture_snapshot
                .as_ref()
                .map(|capture| &capture.wire_debug.raw_upstream_stream),
        },
        "processing": {
            "terminalStatus": status,
            "terminalMessage": terminal_message,
            "estimatedOutputTokensFromForwardedStream": estimated_output_tokens,
            "usageCapture": capture_snapshot
                .as_ref()
                .map(account_usage_debug_capture),
            "billing": billing.map(|billing| {
                json!({
                    "rawUsage": billing.raw_usage,
                    "shapedUsage": billing.shaped_usage,
                    "reportedUsage": billing.reported_usage,
                    "usageEstimated": billing.usage_estimated,
                    "usageEstimateReason": billing.usage_estimate_reason.as_deref(),
                    "usageCandidatePath": billing.usage_candidate_path.as_deref(),
                    "usageProjectionApplied": billing.usage_projection_applied,
                    "bodyUsageProjectionApplied": billing.body_usage_projection_applied,
                })
            }),
        },
        "downstream": {
            "processedStream": capture_snapshot
                .as_ref()
                .map(|capture| &capture.wire_debug.processed_downstream_stream),
        },
    });
    spawn_account_wire_debug_write(config, route, "stream", payload);
}

#[cfg(test)]
pub(super) fn collect_account_usage_debug_candidates(
    value: &serde_json::Value,
) -> Vec<ExternalUsageDebugUsageCandidate> {
    collect_account_usage_debug_candidates_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        value,
    )
}

fn collect_account_usage_debug_candidates_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    value: &serde_json::Value,
) -> Vec<ExternalUsageDebugUsageCandidate> {
    adapter.debug_summarizer().usage_candidates(value)
}

#[cfg(test)]
pub(super) fn record_external_usage_debug_sse_event(
    event: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    plan: ExternalStreamProcessingPlan,
) {
    if !plan.usage_debug_enabled {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let text = String::from_utf8_lossy(event);
    let mut event_name: Option<String> = None;
    let mut payload_type: Option<String> = None;
    let mut usage_candidates = Vec::new();
    let mut saw_usage = false;
    let mut data_lines_seen = 0u64;
    let mut done_events_seen = 0u64;
    let mut json_parse_errors = 0u64;

    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = trimmed_line_end.strip_prefix("event:") {
            let value = value.trim();
            if !value.is_empty() {
                event_name = Some(value.to_string());
            }
            continue;
        }
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        data_lines_seen = data_lines_seen.saturating_add(1);
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if data_json == "[DONE]" {
            done_events_seen = done_events_seen.saturating_add(1);
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(data_json) {
            Ok(value) => {
                payload_type = payload_type.or_else(|| {
                    value
                        .get("type")
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                });
                let candidates = collect_account_usage_debug_candidates(&value);
                if !candidates.is_empty() {
                    saw_usage = true;
                    usage_candidates.extend(candidates);
                    if usage_candidates.len() > ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
                        usage_candidates.truncate(ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT);
                    }
                }
            }
            Err(_) => {
                json_parse_errors = json_parse_errors.saturating_add(1);
            }
        }
    }

    let mut capture = capture.lock();
    let debug = &mut capture.debug_stream;
    debug.events_seen = debug.events_seen.saturating_add(1);
    debug.data_lines_seen = debug.data_lines_seen.saturating_add(data_lines_seen);
    debug.done_events_seen = debug.done_events_seen.saturating_add(done_events_seen);
    debug.json_parse_errors = debug.json_parse_errors.saturating_add(json_parse_errors);
    debug.raw_stream_bytes_seen = debug
        .raw_stream_bytes_seen
        .saturating_add(event.len() as u64);
    if let Some(event_name) = event_name.as_deref().or(payload_type.as_deref()) {
        *debug.event_types.entry(event_name.to_string()).or_default() += 1;
    }
    if saw_usage {
        debug.usage_events_seen = debug.usage_events_seen.saturating_add(1);
        for candidate in &usage_candidates {
            *debug.usage_paths.entry(candidate.path.clone()).or_default() += 1;
        }
        if debug.raw_usage_event_samples.len() < ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
            let raw_event_cap = event.len().min(ACCOUNT_USAGE_DEBUG_EVENT_SAMPLE_BYTES);
            let raw_event_preview = &event[..raw_event_cap];
            debug
                .raw_usage_event_samples
                .push(ExternalUsageDebugRawEventSample {
                    event: event_name,
                    payload_type,
                    raw_event_utf8: String::from_utf8_lossy(raw_event_preview).to_string(),
                    raw_event_base64: BASE64_STANDARD.encode(raw_event_preview),
                    raw_event_truncated: event.len() > raw_event_cap,
                    usage_candidates,
                });
        }
    }
    let max_preview = plan.usage_debug_max_body_bytes;
    if max_preview > 0 && debug.raw_stream_preview_base64.len() < max_preview.saturating_mul(2) {
        let existing = BASE64_STANDARD
            .decode(debug.raw_stream_preview_base64.as_bytes())
            .unwrap_or_default();
        if existing.len() < max_preview {
            let remaining = max_preview - existing.len();
            let append = &event[..event.len().min(remaining)];
            let mut combined = existing;
            combined.extend_from_slice(append);
            debug.raw_stream_preview_base64 = BASE64_STANDARD.encode(&combined);
            debug.raw_stream_preview_utf8 = String::from_utf8_lossy(&combined).to_string();
            if event.len() > append.len() {
                debug.raw_stream_preview_truncated = true;
            }
        } else {
            debug.raw_stream_preview_truncated = true;
        }
    }
    if max_preview > 0 && debug.raw_stream_bytes_seen as usize > max_preview {
        debug.raw_stream_preview_truncated = true;
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum ExternalWireDebugStreamSide {
    RawUpstream,
    ProcessedDownstream,
}

impl ExternalWireDebugSseCapture {
    fn append_preview(&mut self, bytes: &[u8], max_preview: usize) {
        self.bytes_seen = self.bytes_seen.saturating_add(bytes.len() as u64);
        if max_preview == 0 {
            return;
        }
        let existing = BASE64_STANDARD
            .decode(self.preview_base64.as_bytes())
            .unwrap_or_default();
        if existing.len() >= max_preview {
            self.preview_truncated = true;
            return;
        }
        let remaining = max_preview - existing.len();
        let append = &bytes[..bytes.len().min(remaining)];
        let mut combined = existing;
        combined.extend_from_slice(append);
        self.preview_base64 = BASE64_STANDARD.encode(&combined);
        self.preview_utf8 = String::from_utf8_lossy(&combined).to_string();
        if append.len() < bytes.len() || self.bytes_seen as usize > max_preview {
            self.preview_truncated = true;
        }
    }
}

#[cfg(test)]
pub(super) fn record_external_wire_debug_sse_bytes(
    bytes: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    plan: ExternalStreamProcessingPlan,
    side: ExternalWireDebugStreamSide,
) {
    if !plan.wire_debug_enabled {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    let target = match side {
        ExternalWireDebugStreamSide::RawUpstream => &mut capture.wire_debug.raw_upstream_stream,
        ExternalWireDebugStreamSide::ProcessedDownstream => {
            &mut capture.wire_debug.processed_downstream_stream
        }
    };
    if matches!(side, ExternalWireDebugStreamSide::ProcessedDownstream) {
        target.chunks_seen = target.chunks_seen.saturating_add(1);
        if bytes.is_empty() {
            target.empty_outputs_seen = target.empty_outputs_seen.saturating_add(1);
            return;
        }
    }
    target.append_preview(bytes, plan.wire_debug_max_body_bytes);
    let mut offset = 0usize;
    while let Some((idx, delimiter_len)) = find_sse_event_delimiter(&bytes[offset..]) {
        let event_end = offset + idx + delimiter_len;
        account_wire_debug_observe_sse_event(&bytes[offset..event_end], target);
        offset = event_end;
    }
    if offset < bytes.len() {
        target.json_parse_errors = target.json_parse_errors.saturating_add(1);
    }
}

#[cfg(test)]
pub(super) fn account_wire_debug_observe_sse_event(
    event: &[u8],
    target: &mut ExternalWireDebugSseCapture,
) {
    let event_index = target.events_seen.saturating_add(1);
    target.events_seen = target.events_seen.saturating_add(1);
    let text = String::from_utf8_lossy(event);
    let mut event_name: Option<String> = None;
    let mut payload_type: Option<String> = None;
    let mut usage_candidates = Vec::new();
    let mut saw_usage = false;

    for line in text.split_inclusive('\n') {
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = trimmed_line_end.strip_prefix("event:") {
            let value = value.trim();
            if !value.is_empty() {
                event_name = Some(value.to_string());
            }
            continue;
        }
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        target.data_lines_seen = target.data_lines_seen.saturating_add(1);
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if data_json == "[DONE]" {
            target.done_events_seen = target.done_events_seen.saturating_add(1);
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(data_json) {
            Ok(value) => {
                payload_type = payload_type.or_else(|| {
                    value
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                });
                account_wire_debug_record_sse_semantic(&mut target.semantic, event_index, &value);
                let candidates = collect_account_usage_debug_candidates(&value);
                if !candidates.is_empty() {
                    saw_usage = true;
                    usage_candidates.extend(candidates);
                    if usage_candidates.len() > ACCOUNT_WIRE_DEBUG_USAGE_SAMPLE_LIMIT {
                        usage_candidates.truncate(ACCOUNT_WIRE_DEBUG_USAGE_SAMPLE_LIMIT);
                    }
                }
            }
            Err(_) => {
                target.json_parse_errors = target.json_parse_errors.saturating_add(1);
            }
        }
    }

    if let Some(event_name) = event_name.as_deref().or(payload_type.as_deref()) {
        *target
            .event_types
            .entry(event_name.to_string())
            .or_default() += 1;
    }
    if saw_usage {
        target.usage_events_seen = target.usage_events_seen.saturating_add(1);
        for candidate in &usage_candidates {
            *target
                .usage_paths
                .entry(candidate.path.clone())
                .or_default() += 1;
        }
        if target.usage_event_samples.len() < ACCOUNT_WIRE_DEBUG_USAGE_SAMPLE_LIMIT {
            let raw_event_cap = event.len().min(ACCOUNT_WIRE_DEBUG_EVENT_SAMPLE_BYTES);
            let raw_event_preview = &event[..raw_event_cap];
            target
                .usage_event_samples
                .push(ExternalUsageDebugRawEventSample {
                    event: event_name,
                    payload_type,
                    raw_event_utf8: String::from_utf8_lossy(raw_event_preview).to_string(),
                    raw_event_base64: BASE64_STANDARD.encode(raw_event_preview),
                    raw_event_truncated: event.len() > raw_event_cap,
                    usage_candidates,
                });
        }
    }
}

#[cfg(test)]
fn account_wire_debug_record_sse_semantic(
    summary: &mut ExternalWireDebugSseSemanticSummary,
    event_index: u64,
    value: &serde_json::Value,
) {
    account_wire_debug_record_sse_semantic_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        summary,
        event_index,
        value,
    )
}

fn account_wire_debug_record_sse_semantic_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    summary: &mut ExternalWireDebugSseSemanticSummary,
    event_index: u64,
    value: &serde_json::Value,
) {
    adapter
        .debug_summarizer()
        .record_sse_value(summary, event_index, value);
}

pub(super) fn record_external_wire_debug_parsed_events(
    events: &[crate::common::contracts::sse::ParsedSseEvent],
    bytes: &[u8],
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    plan: ExternalStreamProcessingPlan,
    side: ExternalWireDebugStreamSide,
) {
    if !plan.wire_debug_enabled {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    let target = match side {
        ExternalWireDebugStreamSide::RawUpstream => &mut capture.wire_debug.raw_upstream_stream,
        ExternalWireDebugStreamSide::ProcessedDownstream => {
            &mut capture.wire_debug.processed_downstream_stream
        }
    };
    if matches!(side, ExternalWireDebugStreamSide::ProcessedDownstream) {
        target.chunks_seen = target.chunks_seen.saturating_add(1);
        if bytes.is_empty() {
            target.empty_outputs_seen = target.empty_outputs_seen.saturating_add(1);
            return;
        }
    }
    target.append_preview(bytes, plan.wire_debug_max_body_bytes);
    for event in events {
        let bytes = event.rendered.as_deref().unwrap_or(&event.original);
        if find_sse_event_delimiter(bytes).is_some() {
            account_wire_debug_observe_parsed_event_with_adapter(plan.adapter(), event, target);
        } else if !bytes.is_empty() {
            target.json_parse_errors = target.json_parse_errors.saturating_add(1);
        }
    }
}

pub(super) fn record_external_usage_debug_parsed_event(
    parsed: &crate::common::contracts::sse::ParsedSseEvent,
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    plan: ExternalStreamProcessingPlan,
) {
    if !plan.usage_debug_enabled {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let event = parsed.rendered.as_deref().unwrap_or(&parsed.original);
    let text = String::from_utf8_lossy(event);
    let mut event_name: Option<String> = None;
    let mut payload_type: Option<String> = None;
    let mut usage_candidates = Vec::new();
    let mut saw_usage = false;
    let mut data_lines_seen = 0u64;
    let mut done_events_seen = 0u64;
    let mut json_parse_errors = parsed
        .lossy_diagnostics
        .as_ref()
        .map_or(0, |diagnostics| diagnostics.json_parse_errors);

    let mut cached_lines = parsed.lines.iter().filter(|line| !line.dropped);
    for (line_index, line) in text.split_inclusive('\n').enumerate() {
        let cached = parsed
            .valid_utf8
            .then(|| cached_lines.next().expect("rendered line alignment"));
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = trimmed_line_end.strip_prefix("event:") {
            let value = value.trim();
            if !value.is_empty() {
                event_name = Some(value.to_string());
            }
            continue;
        }
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        data_lines_seen = data_lines_seen.saturating_add(1);
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if plan.adapter().stream_semantics().is_done_data(data_json) {
            done_events_seen = done_events_seen.saturating_add(1);
            continue;
        }
        let value = if parsed.valid_utf8 {
            cached.and_then(|line| line.data.as_ref()?.value.as_ref())
        } else {
            parsed
                .lossy_diagnostics
                .as_ref()
                .expect("invalid UTF-8 diagnostics are prepared before stream observation")
                .line_values[line_index]
                .as_ref()
        };
        match value {
            Some(value) => {
                payload_type = payload_type.or_else(|| {
                    value
                        .get("type")
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                });
                let candidates =
                    collect_account_usage_debug_candidates_with_adapter(plan.adapter(), value);
                if !candidates.is_empty() {
                    saw_usage = true;
                    usage_candidates.extend(candidates);
                    if usage_candidates.len() > ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
                        usage_candidates.truncate(ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT);
                    }
                }
            }
            None if parsed.valid_utf8 => {
                json_parse_errors = json_parse_errors.saturating_add(1);
            }
            None => {}
        }
    }

    let mut capture = capture.lock();
    let debug = &mut capture.debug_stream;
    debug.events_seen = debug.events_seen.saturating_add(1);
    debug.data_lines_seen = debug.data_lines_seen.saturating_add(data_lines_seen);
    debug.done_events_seen = debug.done_events_seen.saturating_add(done_events_seen);
    debug.json_parse_errors = debug.json_parse_errors.saturating_add(json_parse_errors);
    debug.raw_stream_bytes_seen = debug
        .raw_stream_bytes_seen
        .saturating_add(event.len() as u64);
    if let Some(event_name) = event_name.as_deref().or(payload_type.as_deref()) {
        *debug.event_types.entry(event_name.to_string()).or_default() += 1;
    }
    if saw_usage {
        debug.usage_events_seen = debug.usage_events_seen.saturating_add(1);
        for candidate in &usage_candidates {
            *debug.usage_paths.entry(candidate.path.clone()).or_default() += 1;
        }
        if debug.raw_usage_event_samples.len() < ACCOUNT_USAGE_DEBUG_USAGE_SAMPLE_LIMIT {
            let raw_event_cap = event.len().min(ACCOUNT_USAGE_DEBUG_EVENT_SAMPLE_BYTES);
            let raw_event_preview = &event[..raw_event_cap];
            debug
                .raw_usage_event_samples
                .push(ExternalUsageDebugRawEventSample {
                    event: event_name,
                    payload_type,
                    raw_event_utf8: String::from_utf8_lossy(raw_event_preview).to_string(),
                    raw_event_base64: BASE64_STANDARD.encode(raw_event_preview),
                    raw_event_truncated: event.len() > raw_event_cap,
                    usage_candidates,
                });
        }
    }
    let max_preview = plan.usage_debug_max_body_bytes;
    if max_preview > 0 && debug.raw_stream_preview_base64.len() < max_preview.saturating_mul(2) {
        let existing = BASE64_STANDARD
            .decode(debug.raw_stream_preview_base64.as_bytes())
            .unwrap_or_default();
        if existing.len() < max_preview {
            let remaining = max_preview - existing.len();
            let append = &event[..event.len().min(remaining)];
            let mut combined = existing;
            combined.extend_from_slice(append);
            debug.raw_stream_preview_base64 = BASE64_STANDARD.encode(&combined);
            debug.raw_stream_preview_utf8 = String::from_utf8_lossy(&combined).to_string();
            if event.len() > append.len() {
                debug.raw_stream_preview_truncated = true;
            }
        } else {
            debug.raw_stream_preview_truncated = true;
        }
    }
    if max_preview > 0 && debug.raw_stream_bytes_seen as usize > max_preview {
        debug.raw_stream_preview_truncated = true;
    }
}

#[cfg(test)]
pub(super) fn account_wire_debug_observe_parsed_event(
    parsed: &crate::common::contracts::sse::ParsedSseEvent,
    target: &mut ExternalWireDebugSseCapture,
) {
    account_wire_debug_observe_parsed_event_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        parsed,
        target,
    )
}

pub(super) fn account_wire_debug_observe_parsed_event_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    parsed: &crate::common::contracts::sse::ParsedSseEvent,
    target: &mut ExternalWireDebugSseCapture,
) {
    let event = parsed.rendered.as_deref().unwrap_or(&parsed.original);
    let event_index = target.events_seen.saturating_add(1);
    target.events_seen = target.events_seen.saturating_add(1);
    let text = String::from_utf8_lossy(event);
    let mut event_name: Option<String> = None;
    let mut payload_type: Option<String> = None;
    let mut usage_candidates = Vec::new();
    let mut saw_usage = false;
    target.json_parse_errors = target.json_parse_errors.saturating_add(
        parsed
            .lossy_diagnostics
            .as_ref()
            .map_or(0, |diagnostics| diagnostics.json_parse_errors),
    );

    let mut cached_lines = parsed.lines.iter().filter(|line| !line.dropped);
    for (line_index, line) in text.split_inclusive('\n').enumerate() {
        let cached = parsed
            .valid_utf8
            .then(|| cached_lines.next().expect("rendered line alignment"));
        let trimmed_line_end = line.trim_end_matches(['\r', '\n']);
        if let Some(value) = trimmed_line_end.strip_prefix("event:") {
            let value = value.trim();
            if !value.is_empty() {
                event_name = Some(value.to_string());
            }
            continue;
        }
        let Some(data) = trimmed_line_end.strip_prefix("data:") else {
            continue;
        };
        target.data_lines_seen = target.data_lines_seen.saturating_add(1);
        let data_json = data.trim();
        if data_json.is_empty() {
            continue;
        }
        if adapter.stream_semantics().is_done_data(data_json) {
            target.done_events_seen = target.done_events_seen.saturating_add(1);
            continue;
        }
        let value = if parsed.valid_utf8 {
            cached.and_then(|line| line.data.as_ref()?.value.as_ref())
        } else {
            parsed
                .lossy_diagnostics
                .as_ref()
                .expect("invalid UTF-8 diagnostics are prepared before stream observation")
                .line_values[line_index]
                .as_ref()
        };
        match value {
            Some(value) => {
                payload_type = payload_type.or_else(|| {
                    value
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                });
                account_wire_debug_record_sse_semantic_with_adapter(
                    adapter,
                    &mut target.semantic,
                    event_index,
                    value,
                );
                let candidates =
                    collect_account_usage_debug_candidates_with_adapter(adapter, value);
                if !candidates.is_empty() {
                    saw_usage = true;
                    usage_candidates.extend(candidates);
                    if usage_candidates.len() > ACCOUNT_WIRE_DEBUG_USAGE_SAMPLE_LIMIT {
                        usage_candidates.truncate(ACCOUNT_WIRE_DEBUG_USAGE_SAMPLE_LIMIT);
                    }
                }
            }
            None if parsed.valid_utf8 => {
                target.json_parse_errors = target.json_parse_errors.saturating_add(1);
            }
            None => {}
        }
    }

    if let Some(event_name) = event_name.as_deref().or(payload_type.as_deref()) {
        *target
            .event_types
            .entry(event_name.to_string())
            .or_default() += 1;
    }
    if saw_usage {
        target.usage_events_seen = target.usage_events_seen.saturating_add(1);
        for candidate in &usage_candidates {
            *target
                .usage_paths
                .entry(candidate.path.clone())
                .or_default() += 1;
        }
        if target.usage_event_samples.len() < ACCOUNT_WIRE_DEBUG_USAGE_SAMPLE_LIMIT {
            let raw_event_cap = event.len().min(ACCOUNT_WIRE_DEBUG_EVENT_SAMPLE_BYTES);
            let raw_event_preview = &event[..raw_event_cap];
            target
                .usage_event_samples
                .push(ExternalUsageDebugRawEventSample {
                    event: event_name,
                    payload_type,
                    raw_event_utf8: String::from_utf8_lossy(raw_event_preview).to_string(),
                    raw_event_base64: BASE64_STANDARD.encode(raw_event_preview),
                    raw_event_truncated: event.len() > raw_event_cap,
                    usage_candidates,
                });
        }
    }
}
