//! 调度职责：errors。

use super::*;

pub(super) const ACCOUNT_RETRY_AFTER_MAX_SECS: u64 = 7 * 24 * 60 * 60;

const MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES: usize = 8192;

pub(super) struct ExternalForwardError {
    pub(super) err: AccountError,
    pub(super) outbound_model: Option<String>,
    pub(super) attempt_rejection: Option<InferenceAttemptRejection>,
}

impl ExternalForwardError {
    pub(super) fn new(err: AccountError, outbound_model: Option<String>) -> Self {
        Self {
            err,
            outbound_model,
            attempt_rejection: None,
        }
    }

    pub(super) fn dispatch_rejected(
        err: AccountError,
        outbound_model: Option<String>,
        rejection: InferenceAttemptRejection,
    ) -> Self {
        Self {
            err,
            outbound_model,
            attempt_rejection: Some(rejection),
        }
    }
}

impl From<AccountError> for ExternalForwardError {
    fn from(err: AccountError) -> Self {
        Self::new(err, None)
    }
}

/// 提前提交模式下下游客户端已断开：不再换池，也不计入池质量或冷却。
pub(super) fn external_early_commit_downstream_gone_error(
    outbound_model: Option<String>,
) -> ExternalForwardError {
    ExternalForwardError::new(
        AccountError {
            status: None,
            message: EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE.to_string(),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: Some(EXTERNAL_EARLY_COMMIT_CLIENT_GONE_REASON),
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

pub(super) const EXTERNAL_EARLY_COMMIT_CLIENT_GONE_REASON: &str = "early_commit_client_gone";

pub(super) const EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE: &str =
    "downstream client disconnected before the external stream produced output";

pub(super) fn account_lease_lost_forward_error(
    outbound_model: Option<String>,
) -> ExternalForwardError {
    ExternalForwardError::new(
        AccountError {
            status: Some(StatusCode::SERVICE_UNAVAILABLE),
            message: "account lease coordination was lost".to_string(),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: None,
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

pub(super) fn inference_attempt_rejection_reason(
    rejection: InferenceAttemptRejection,
) -> &'static str {
    match rejection {
        InferenceAttemptRejection::Exhausted => "inference_attempt_limit",
        InferenceAttemptRejection::ReservedForFallback => "inference_attempt_reserved_for_fallback",
        InferenceAttemptRejection::DownstreamCommitted => "downstream_committed",
    }
}

pub(super) fn external_attempt_rejection_final_error(
    route: &DispatchRequest,
    attempts: Vec<AccountAttempt>,
) -> AccountFinalError {
    AccountFinalError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        response_error_type: "service_unavailable".to_string(),
        route_error_type: "inference_attempt_policy".to_string(),
        message: "The request could not be completed. Please try again shortly.".to_string(),
        error_id: route.ctx.error_id.clone(),
        retryable: false,
        attempts,
        pool_id: None,
        pool_name: None,
    }
}

#[derive(Debug, Clone)]
pub(super) struct ExternalStreamErrorMask {
    pub(super) request_id: String,
    pub(super) error_id: String,
    pub(super) pool_id: u64,
    pub(super) pool_name: String,
}

pub enum AccountForwardOutcome {
    Response(Response),
    FinalError(AccountFinalError),
}

#[derive(Debug, Clone)]
pub struct AccountFinalError {
    pub status: StatusCode,
    pub response_error_type: String,
    pub route_error_type: String,
    pub message: String,
    pub error_id: String,
    pub retryable: bool,
    pub attempts: Vec<AccountAttempt>,
    pub pool_id: Option<u64>,
    pub pool_name: Option<String>,
}

impl AccountFinalError {
    #[cfg(test)]
    pub fn public_error(&self) -> UsagePublicError {
        UsagePublicError {
            status_code: self.public_status().as_u16(),
            error_type: self.public_error_type().to_string(),
            message: self.public_message(&self.error_id),
        }
    }

    pub fn public_error_for_adapter(
        &self,
        adapter: &'static dyn crate::platform::PlatformAdapter,
        request_id: &str,
    ) -> UsagePublicError {
        self.public_error_for_renderer(adapter.error_renderer(), request_id)
    }

    fn public_error_for_renderer(
        &self,
        renderer: &dyn crate::platform::errors::DownstreamErrorRenderer,
        request_id: &str,
    ) -> UsagePublicError {
        let error = self.prepared_public_error(renderer, request_id);
        UsagePublicError {
            status_code: error.status.as_u16(),
            error_type: error.error_type,
            message: error.message,
        }
    }

    fn prepared_public_error(
        &self,
        renderer: &dyn crate::platform::errors::DownstreamErrorRenderer,
        request_id: &str,
    ) -> PublicError {
        renderer.prepare_public_error(
            PublicError {
                status: self.public_status(),
                error_type: self.public_error_type().to_string(),
                message: self.public_message_base().to_string(),
                headers: Vec::new(),
            },
            &self.error_id,
            request_id,
        )
    }

    #[cfg(test)]
    pub fn into_response(self, request_id: &str) -> Response {
        self.into_response_with_adapter(
            request_id,
            crate::platform::adapter(crate::platform::Platform::Claude),
        )
    }

    pub fn into_response_with_adapter(
        self,
        request_id: &str,
        adapter: &'static dyn crate::platform::PlatformAdapter,
    ) -> Response {
        let renderer = adapter.error_renderer();
        let public_error = self.prepared_public_error(renderer, request_id);
        let public_status = public_error.status;
        let public_error_type = public_error.error_type.as_str();
        tracing::warn!(
            request_id,
            error_id = %self.error_id,
            status = self.status.as_u16(),
            public_status = public_status.as_u16(),
            response_error_type = %self.response_error_type,
            public_error_type = public_error_type,
            route_error_type = %self.route_error_type,
            retryable = self.retryable,
            pool_id = ?self.pool_id,
            pool_name = ?self.pool_name,
            attempts = ?self.attempts,
            external_message = %self.message,
            "account final error"
        );
        crate::diagnostics::capture::record("client_response", Some(request_id), || {
            json!({
                "kind": "error",
                "status": public_status.as_u16(),
                "body": renderer.response_value(&public_error, request_id),
            })
        });
        renderer.render(&public_error, request_id)
    }

    fn public_status(&self) -> StatusCode {
        if self.route_error_type == "model_not_found" {
            return StatusCode::NOT_FOUND;
        }
        if self.is_rate_limit() {
            return StatusCode::TOO_MANY_REQUESTS;
        }
        if self.is_public_invalid_request() {
            return StatusCode::BAD_REQUEST;
        }
        if self.is_upstream_overloaded() || self.is_capacity_like() {
            return StatusCode::from_u16(529).unwrap();
        }
        StatusCode::BAD_GATEWAY
    }

    /// 过载：上游报 503 / 官方 529 overloaded，或内部容量类错误（内部同样用 503 标记）。
    /// 对外统一 529 overloaded_error + "服务繁忙"，客户端会退避重试；不能当成 502 网关错误，
    /// 也不能说成"没有及时响应"。
    fn is_upstream_overloaded(&self) -> bool {
        self.status == StatusCode::SERVICE_UNAVAILABLE || self.status.as_u16() == 529
    }

    pub(super) fn public_error_type(&self) -> &'static str {
        if self.route_error_type == "model_not_found" {
            return "not_found_error";
        }
        if self.is_rate_limit() {
            return "rate_limit_error";
        }
        if self.is_public_invalid_request() {
            return "invalid_request_error";
        }
        if self.is_upstream_overloaded() || self.is_capacity_like() {
            return "overloaded_error";
        }
        "api_error"
    }

    #[cfg(test)]
    pub(super) fn public_message(&self, external_error_id: &str) -> String {
        envelope::public_message_with_error_id(self.public_message_base(), external_error_id)
    }

    fn public_message_base(&self) -> &str {
        if self.route_error_type == "model_not_found" {
            return &self.message;
        }
        if self.is_rate_limit() {
            envelope::PUBLIC_RATE_LIMIT_MESSAGE
        } else if self.is_external_image_too_large() {
            envelope::PUBLIC_IMAGE_TOO_LARGE_MESSAGE
        } else if self.is_external_payload_too_large() {
            "prompt is too long: Request input content length exceeded the external upstream threshold. This limit is separate from the model context window. Reduce oversized tools, system prompt, documents, images, tool results, or conversation history and retry."
        } else if self.is_external_context_window_full() {
            "prompt is too long: Context window is full for the external model. Reduce conversation history, system prompt, tools, documents, images, or tool results and retry."
        } else if self.is_public_invalid_request() {
            envelope::PUBLIC_INVALID_REQUEST_MESSAGE
        } else if self.is_upstream_overloaded() {
            envelope::PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE
        } else {
            envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE
        }
    }

    pub fn is_public_invalid_request(&self) -> bool {
        self.status == StatusCode::BAD_REQUEST
            && !self.retryable
            && matches!(
                self.route_error_type.as_str(),
                "bad_request" | "client_error"
            )
    }

    pub fn is_rate_limit(&self) -> bool {
        self.status == StatusCode::TOO_MANY_REQUESTS
            || self.route_error_type == "rate_limit"
            || self
                .message
                .to_ascii_lowercase()
                .contains("too many requests")
            || self
                .message
                .to_ascii_lowercase()
                .contains("service_request_rate_exceeded")
    }

    pub fn is_timeout_like(&self) -> bool {
        let lower = self.message.to_ascii_lowercase();
        self.status == StatusCode::REQUEST_TIMEOUT
            || self.status == StatusCode::GATEWAY_TIMEOUT
            || lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("deadline")
    }

    pub fn is_external_image_too_large(&self) -> bool {
        self.status == StatusCode::BAD_REQUEST && self.message == EXTERNAL_IMAGE_TOO_LARGE_MESSAGE
    }

    pub fn is_external_payload_too_large(&self) -> bool {
        if self.status != StatusCode::BAD_REQUEST {
            return false;
        }
        let lower = self.message.to_ascii_lowercase();
        lower.contains("request payload is too large")
            || lower.contains("content length exceeded")
            || lower.contains("content_length_exceeds_threshold")
    }

    pub fn is_external_context_window_full(&self) -> bool {
        if self.status != StatusCode::BAD_REQUEST {
            return false;
        }
        let lower = self.message.to_ascii_lowercase();
        lower.contains("context window is full")
            || lower.contains("prompt is too long")
            || lower.contains("input is too long")
    }

    pub fn is_capacity_like(&self) -> bool {
        matches!(
            self.route_error_type.as_str(),
            "account_capacity_full"
                | "account_queue_full"
                | "account_wait_timeout"
                | "account_cooldown"
                | "account_coordinator_unavailable"
        )
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct UsageErrorDiagnostics {
    pub(super) status_code: Option<u16>,
    pub(super) source: Option<String>,
    pub(super) error_id: Option<String>,
    pub(super) metadata: Option<serde_json::Value>,
    pub(super) public_error: Option<UsagePublicError>,
    pub(super) raw_upstream_error: Option<RawUpstreamError>,
}

pub(super) fn external_pre_output_stream_protocol_error(
    message: impl Into<String>,
    protocol_error: &'static str,
    config: &AccountsConfig,
    outbound_model: Option<String>,
) -> ExternalForwardError {
    ExternalForwardError::new(
        AccountError {
            status: Some(StatusCode::OK),
            message: message.into(),
            retryable: true,
            auto_disable_reason: None,
            cooldown: Some((
                Duration::from_secs(config.protocol_error_cooldown_secs.max(1)),
                "protocol_error".to_string(),
            )),
            protocol_error: Some(protocol_error),
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

/// Whether a pool failure happened on a stream before any downstream output: a stream error
/// event, read error, EOF, idle or first-output timeout before semantic output.
pub(super) fn external_error_is_pre_output_stream_failure(err: &AccountError) -> bool {
    err.protocol_error
        .is_some_and(|reason| reason.starts_with("stream_pre_output_"))
        || err.message.contains("before semantic output")
        || err.message.contains("produced no semantic output")
        || err.message.contains("stream pre-output read failed")
}

pub(super) fn external_pre_output_stream_network_error(
    message: impl Into<String>,
    config: &AccountsConfig,
    outbound_model: Option<String>,
) -> ExternalForwardError {
    ExternalForwardError::new(
        AccountError {
            status: None,
            message: message.into(),
            retryable: true,
            auto_disable_reason: None,
            cooldown: Some((
                Duration::from_secs(config.network_error_cooldown_secs.max(1)),
                "network_error".to_string(),
            )),
            protocol_error: None,
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

#[cfg(test)]
pub(super) fn external_final_error_from_error(
    pool: Option<&Account>,
    attempts: Vec<AccountAttempt>,
    err: &AccountError,
    error_id: &str,
) -> AccountFinalError {
    external_final_error_from_error_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        pool,
        attempts,
        err,
        error_id,
    )
}

fn normalized_final_error_status(
    classifier: &dyn crate::platform::errors::UpstreamErrorClassifier,
    err: &AccountError,
) -> StatusCode {
    if classifier.is_client_request_error(err) {
        StatusCode::BAD_REQUEST
    } else {
        err.status.unwrap_or(StatusCode::BAD_GATEWAY)
    }
}

pub(super) fn external_final_error_from_error_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    pool: Option<&Account>,
    attempts: Vec<AccountAttempt>,
    err: &AccountError,
    error_id: &str,
) -> AccountFinalError {
    AccountFinalError {
        status: normalized_final_error_status(adapter.error_classifier(), err),
        response_error_type: anthropic_error_type_for_external_error_with_adapter(adapter, err)
            .to_string(),
        route_error_type: error_type_for_external_error_with_adapter(adapter, err),
        message: err.message.clone(),
        error_id: error_id.to_string(),
        retryable: err.retryable,
        attempts,
        pool_id: pool.map(|pool| pool.id),
        pool_name: pool.map(|pool| pool.name.clone()),
    }
}

#[cfg(test)]
pub(super) fn external_public_error_from_parts(
    status: StatusCode,
    route_error_type: &str,
    retryable: bool,
    message: &str,
    error_id: &str,
) -> UsagePublicError {
    let final_error = AccountFinalError {
        status,
        response_error_type: "api_error".to_string(),
        route_error_type: route_error_type.to_string(),
        message: message.to_string(),
        error_id: error_id.to_string(),
        retryable,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    };
    final_error.public_error()
}

pub(super) fn external_public_error_from_parts_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    request_id: &str,
    status: StatusCode,
    route_error_type: &str,
    retryable: bool,
    message: &str,
    error_id: &str,
) -> UsagePublicError {
    let status = if route_error_type == "bad_request" {
        normalized_final_error_status(
            adapter.error_classifier(),
            &AccountError {
                status: Some(status),
                message: message.to_string(),
                retryable,
                auto_disable_reason: None,
                cooldown: None,
                protocol_error: None,
                raw_upstream_error: None,
            },
        )
    } else {
        status
    };
    AccountFinalError {
        status,
        response_error_type: "api_error".to_string(),
        route_error_type: route_error_type.to_string(),
        message: message.to_string(),
        error_id: error_id.to_string(),
        retryable,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    }
    .public_error_for_adapter(adapter, request_id)
}

pub(super) fn external_stream_public_error_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    request_id: &str,
    error_type: &str,
    error_id: &str,
) -> UsagePublicError {
    let renderer = adapter.error_renderer();
    let message = match error_type {
        "invalid_request_error" => envelope::PUBLIC_INVALID_REQUEST_MESSAGE,
        "rate_limit_error" => envelope::PUBLIC_RATE_LIMIT_MESSAGE,
        _ => envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
    };
    let public = renderer.prepare_public_error(
        PublicError {
            status: renderer.stream_public_status(),
            error_type: error_type.to_string(),
            message: message.to_string(),
            headers: Vec::new(),
        },
        error_id,
        request_id,
    );
    UsagePublicError {
        status_code: public.status.as_u16(),
        error_type: public.error_type,
        message: public.message,
    }
}

pub(super) fn external_capacity_error(
    reason: PoolCapacityWaitReason,
) -> (&'static str, &'static str) {
    match reason {
        PoolCapacityWaitReason::Full => ("account_capacity_full", "Request capacity is full"),
        PoolCapacityWaitReason::Cooldown => (
            "account_cooldown",
            "Request capacity is temporarily cooling down",
        ),
        PoolCapacityWaitReason::ModelUnavailable => (
            "model_unavailable",
            "External fallback model is temporarily unavailable",
        ),
        PoolCapacityWaitReason::CoordinatorUnavailable => (
            "account_coordinator_unavailable",
            "Request capacity coordinator is temporarily unavailable",
        ),
    }
}

pub(super) fn external_capacity_final_error(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
    error_id: &str,
) -> AccountFinalError {
    let retryable = code != "account_deadline_exceeded";
    AccountFinalError {
        status,
        response_error_type: code.to_string(),
        route_error_type: code.to_string(),
        message: message.into(),
        error_id: error_id.to_string(),
        retryable,
        attempts: Vec::new(),
        pool_id: None,
        pool_name: None,
    }
}

pub(super) fn should_defer_synthetic_capacity_error_to_last_pool_error(
    err: &AccountFinalError,
) -> bool {
    err.pool_id.is_none()
        && matches!(
            err.route_error_type.as_str(),
            "account_capacity_full"
                | "account_queue_full"
                | "account_wait_timeout"
                | "account_cooldown"
                | "account_coordinator_unavailable"
                | "model_unavailable"
        )
}

fn compact_usage_error_message(message: &str) -> (String, bool) {
    if message.len() <= MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES {
        return (message.to_string(), false);
    }
    let mut out = String::with_capacity(MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES + 3);
    for ch in message.chars() {
        if out.len() + ch.len_utf8() > MAX_RECORDED_EXTERNAL_ERROR_MESSAGE_BYTES {
            out.push_str("...");
            return (out, true);
        }
        out.push(ch);
    }
    (out, false)
}

pub(super) fn external_error_record_message(err: &AccountError) -> (String, bool) {
    compact_usage_error_message(&err.message)
}

fn metadata_insert(
    map: &mut serde_json::Map<String, serde_json::Value>,
    key: &'static str,
    value: impl Into<serde_json::Value>,
) {
    map.insert(key.to_string(), value.into());
}

pub(super) fn external_error_diagnostics(
    route: &DispatchRequest,
    err: &AccountError,
    response_error_type: &str,
    message_truncated: bool,
) -> UsageErrorDiagnostics {
    let mut metadata = serde_json::Map::new();
    metadata_insert(&mut metadata, "responseErrorType", response_error_type);
    metadata_insert(&mut metadata, "retryable", err.retryable);
    if let Some(reason) = err.auto_disable_reason.as_deref() {
        metadata_insert(&mut metadata, "autoDisableReason", reason);
    }
    if let Some((duration, reason)) = err.cooldown.as_ref() {
        if reason == "model_unavailable" || should_mark_account_hard_cooldown(reason) {
            metadata_insert(&mut metadata, "cooldownReason", reason.as_str());
            if !duration.is_zero() {
                metadata_insert(
                    &mut metadata,
                    "cooldownMs",
                    serde_json::Value::from(duration.as_millis() as u64),
                );
            }
        } else if should_record_account_soft_failure(reason) {
            metadata_insert(&mut metadata, "softFailureReason", reason.as_str());
            metadata_insert(
                &mut metadata,
                "softFailureWindowSecs",
                ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS as u64,
            );
        }
    }
    if message_truncated {
        metadata_insert(&mut metadata, "messageTruncated", true);
    }
    if let Some(protocol_error) = err.protocol_error {
        metadata_insert(&mut metadata, "protocolError", protocol_error);
    }

    let route_error_type = error_type_for_external_error_with_adapter(route.ctx.adapter, err);
    let public_error = Some(external_public_error_from_parts_with_adapter(
        route.ctx.adapter,
        &route.ctx.request_id,
        normalized_final_error_status(route.ctx.adapter.error_classifier(), err),
        &route_error_type,
        err.retryable,
        &err.message,
        &route.ctx.error_id,
    ));

    UsageErrorDiagnostics {
        status_code: err.status.map(|status| status.as_u16()),
        source: Some("external_account".to_string()),
        error_id: Some(route.ctx.error_id.clone()),
        metadata: (!metadata.is_empty()).then_some(serde_json::Value::Object(metadata)),
        public_error,
        raw_upstream_error: err.raw_upstream_error.clone(),
    }
}

pub(super) fn synthetic_external_error_diagnostics(
    route: &DispatchRequest,
    status: StatusCode,
    source: &'static str,
) -> UsageErrorDiagnostics {
    UsageErrorDiagnostics {
        status_code: Some(status.as_u16()),
        source: Some(source.to_string()),
        error_id: Some(route.ctx.error_id.clone()),
        metadata: Some(json!({ "syntheticStatus": true })),
        public_error: None,
        raw_upstream_error: None,
    }
}

pub(super) fn synthetic_external_capacity_error_diagnostics(
    route: &DispatchRequest,
    status: StatusCode,
    source: &'static str,
    config: &AccountsConfig,
    context: Option<&PoolCapacityWaitContext>,
) -> UsageErrorDiagnostics {
    let mut metadata = serde_json::Map::new();
    metadata_insert(&mut metadata, "syntheticStatus", true);
    metadata_insert(
        &mut metadata,
        "capacityMode",
        match config.capacity_mode {
            CapacityMode::FailFast => "fail_fast",
            CapacityMode::Wait => "wait",
        },
    );
    metadata_insert(
        &mut metadata,
        "maxQueuedRequests",
        config.effective_max_queued_requests(route.ctx.facts.platform),
    );
    if let Some(context) = context {
        metadata_insert(&mut metadata, "capacityWaitReason", context.reason.as_str());
        metadata_insert(
            &mut metadata,
            "eligiblePools",
            context.eligible_pools as u64,
        );
        metadata_insert(
            &mut metadata,
            "availablePools",
            context.available_pools as u64,
        );
        metadata_insert(
            &mut metadata,
            "temporaryUnavailablePools",
            context.temporary_unavailable_pools as u64,
        );
        if let Some(kind) = context.coordinator_unavailable_kind {
            metadata_insert(&mut metadata, "coordinatorUnavailableKind", kind.as_str());
        }
        if let Some(reason) = context.cooldown_reason.as_deref() {
            metadata_insert(&mut metadata, "cooldownReason", reason);
        }
        if let Some(scope) = context.cooldown_scope {
            metadata_insert(&mut metadata, "cooldownScope", scope.as_str());
        }
        if let Some(remaining_secs) = context.cooldown_remaining_secs {
            metadata_insert(&mut metadata, "cooldownRemainingSecs", remaining_secs);
        }
    }
    UsageErrorDiagnostics {
        status_code: Some(status.as_u16()),
        source: Some(source.to_string()),
        error_id: Some(route.ctx.error_id.clone()),
        metadata: Some(serde_json::Value::Object(metadata)),
        public_error: None,
        raw_upstream_error: None,
    }
}

const EXTERNAL_IMAGE_TOO_LARGE_MESSAGE: &str =
    "external upstream rejected the request because an image exceeds the size limit";

fn external_retry_after_duration(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    if value.is_empty() {
        return None;
    }

    let duration = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds.max(1))
    } else {
        let retry_at = DateTime::parse_from_rfc2822(value)
            .ok()?
            .with_timezone(&Utc);
        let seconds = retry_at
            .signed_duration_since(Utc::now())
            .num_seconds()
            .max(1) as u64;
        Duration::from_secs(seconds)
    };

    Some(
        duration
            .max(Duration::from_secs(1))
            .min(Duration::from_secs(ACCOUNT_RETRY_AFTER_MAX_SECS)),
    )
}

#[cfg(test)]
pub(super) fn error_type_for_external_error(error: &AccountError) -> String {
    error_type_for_external_error_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        error,
    )
}

pub(super) fn error_type_for_external_error_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    error: &AccountError,
) -> String {
    adapter.error_classifier().route_error_type(error)
}

#[cfg(test)]
pub(super) fn anthropic_error_type_for_external_error(error: &AccountError) -> &'static str {
    anthropic_error_type_for_external_error_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        error,
    )
}

pub(super) fn anthropic_error_type_for_external_error_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    error: &AccountError,
) -> &'static str {
    adapter.error_renderer().error_type(error)
}

#[cfg(test)]
pub(super) fn classify_external_error(
    status: StatusCode,
    body: Bytes,
    headers: HeaderMap,
    config: &AccountsConfig,
) -> AccountError {
    classify_external_error_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        status,
        body,
        headers,
        config,
    )
}

pub(super) fn classify_external_error_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    status: StatusCode,
    body: Bytes,
    headers: HeaderMap,
    config: &AccountsConfig,
) -> AccountError {
    let retry_after = external_retry_after_duration(&headers);
    let mut failure = adapter.error_classifier().classify(
        status,
        body,
        headers,
        &error_classifier_config(config),
        retry_after,
    );
    apply_retry_status_policy(adapter.error_classifier(), config, &mut failure);
    failure
}

fn error_classifier_config(config: &AccountsConfig) -> ErrorClassifierConfig {
    ErrorClassifierConfig {
        rate_limit_cooldown_secs: config.rate_limit_cooldown_secs,
        server_error_cooldown_secs: config.server_error_cooldown_secs,
        protocol_error_cooldown_secs: config.protocol_error_cooldown_secs,
        model_unavailable_cooldown_secs: config.model_unavailable_cooldown_secs,
        model_unavailable_cooldown_enabled: config.model_unavailable_cooldown_mode
            != crate::config::ModelUnavailableCooldownMode::Disabled,
    }
}

pub(super) fn classify_success_error_with_classifier(
    classifier: &dyn crate::platform::errors::UpstreamErrorClassifier,
    status: StatusCode,
    body: &Bytes,
    headers: &HeaderMap,
    config: &AccountsConfig,
) -> Option<AccountError> {
    let mut failure = classifier.success_error_failure(
        status,
        body,
        headers,
        &error_classifier_config(config),
        external_retry_after_duration(headers),
    )?;
    apply_retry_status_policy(classifier, config, &mut failure);
    Some(failure)
}

fn apply_retry_status_policy(
    classifier: &dyn crate::platform::errors::UpstreamErrorClassifier,
    config: &AccountsConfig,
    failure: &mut AccountError,
) {
    if classifier.retry_status_policy_applies(failure) {
        failure.retryable = failure.status.is_some_and(|status| {
            config.retry_status_codes().contains(&status.as_u16())
                || config
                    .same_pool_retry_status_codes()
                    .contains(&status.as_u16())
        });
    }
}

#[cfg(test)]
#[path = "errors_g4_public_tests.rs"]
mod g4_public_tests;

#[cfg(test)]
#[path = "errors_g4_effects_tests.rs"]
mod g4_effects_tests;

#[cfg(test)]
#[path = "errors_g4_success_error_tests.rs"]
mod g4_success_error_tests;
