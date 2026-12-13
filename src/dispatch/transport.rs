//! 调度职责：transport。

use super::*;

pub(super) const DEFAULT_ACCOUNT_REQUEST_TIMEOUT_SECS: u64 = 180;

pub(super) const ACCOUNT_ERROR_RESPONSE_MAX_BYTES: usize = 1024 * 1024;

pub(super) const ACCOUNT_NON_STREAM_RESPONSE_MAX_BYTES: usize = 16 * 1024 * 1024;

const ACCOUNT_DEFAULT_RESPONSE_BODY_TIMEOUT_SECS: u64 = 180;

pub(super) fn external_dispatch_deadline(
    route: &DispatchRequest,
    config: &AccountsConfig,
) -> Option<Instant> {
    let timeout_secs = if route.is_stream() {
        config
            .stream_request_timeout_secs
            .max(config.request_timeout_secs)
    } else {
        config.request_timeout_secs
    };
    let configured =
        (timeout_secs > 0).then(|| route.ctx.started_at() + Duration::from_secs(timeout_secs));
    let shared = route.ctx.budget.dispatch_deadline().map(Instant::from_std);
    match (configured, shared) {
        (Some(configured), Some(shared)) => Some(configured.min(shared)),
        (Some(configured), None) => Some(configured),
        (None, Some(shared)) => Some(shared),
        (None, None) => None,
    }
}

/// 非流式请求自身的超时预算：从请求开始算 `requestTimeoutSecs`，换池重试共用这一个预算。
///
/// 共享调度截止时间（`credentialDispatchMaxWaitSecs`，默认 30 秒）只约束排队和换池前的等待，
/// 不参与这里的计算；否则请求发出后会在 30 秒处被切断，慢但正常的非流式响应永远拿不到。
fn external_non_stream_request_remaining(
    route: &DispatchRequest,
    config: &AccountsConfig,
) -> Option<Duration> {
    (!route.is_stream() && config.request_timeout_secs > 0)
        .then(|| route.ctx.started_at() + Duration::from_secs(config.request_timeout_secs))
        .map(|deadline| deadline.saturating_duration_since(Instant::now()))
        .filter(|duration| !duration.is_zero())
}

pub(super) fn external_request_send_timeout(
    route: &DispatchRequest,
    config: &AccountsConfig,
) -> Option<Duration> {
    let configured = if route.is_stream() {
        (config.stream_request_timeout_secs > 0)
            .then(|| Duration::from_secs(config.stream_request_timeout_secs))
    } else {
        (config.request_timeout_secs > 0).then(|| Duration::from_secs(config.request_timeout_secs))
    };
    match (
        configured,
        external_non_stream_request_remaining(route, config),
    ) {
        (Some(configured), Some(remaining)) => Some(configured.min(remaining)),
        (configured, remaining) => configured.or(remaining),
    }
}

fn external_response_body_timeout_secs(route: &DispatchRequest, config: &AccountsConfig) -> u64 {
    let configured = if config.request_timeout_secs == 0 {
        ACCOUNT_DEFAULT_RESPONSE_BODY_TIMEOUT_SECS
    } else {
        config.request_timeout_secs
    };
    external_non_stream_request_remaining(route, config)
        .map(|remaining| configured.min(remaining.as_secs().max(1)))
        .unwrap_or(configured)
}

pub(super) fn account_reqwest_client(
    wire_profile: AccountWireProfile,
    tls_profile: AccountTlsProfile,
) -> reqwest::Client {
    let mut builder = reqwest::Client::builder().no_proxy();
    if matches!(wire_profile, AccountWireProfile::Http1TitleCase) {
        builder = builder.http1_only().http1_title_case_headers();
    }
    if matches!(tls_profile, AccountTlsProfile::NativeTls) {
        builder = apply_account_native_tls_profile(builder);
    }
    builder.build().unwrap_or_else(|err| {
        tracing::warn!(
            error = %err,
            wire_profile = wire_profile.as_str(),
            tls_profile = tls_profile.as_str(),
            "account transport profile client build failed, falling back to default reqwest client"
        );
        reqwest::Client::new()
    })
}

#[cfg(feature = "native-tls")]
fn apply_account_native_tls_profile(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    builder.use_native_tls()
}

#[cfg(not(feature = "native-tls"))]
fn apply_account_native_tls_profile(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    tracing::warn!(
        "account tlsProfile=native_tls requested but binary was built without native-tls feature"
    );
    builder
}

pub(super) struct ExternalForwardResponse {
    pub(super) response: Response,
    pub(super) outbound_model: Option<String>,
    pub(super) outbound_body: Bytes,
    pub(super) billing: Option<AccountBilling>,
    pub(super) downstream_stop_reason: Option<String>,
    pub(super) stream_usage_capture: Option<Arc<SyncMutex<ExternalUsageCapture>>>,
    pub(super) stream_usage_projection: Option<ExternalUsageProjectionContext>,
}

pub(super) struct PreparedExternalForwardRequest {
    pub(super) request: reqwest::RequestBuilder,
    pub(super) outbound_model: Option<String>,
    pub(super) outbound_body: Bytes,
    pub(super) known_tool_names: Arc<Vec<String>>,
    pub(super) response_body_timeout_secs: u64,
}

pub(super) fn external_response_body_read_error(
    err: HttpSendError,
    status: StatusCode,
    max_bytes: usize,
    outbound_model: Option<String>,
) -> ExternalForwardError {
    let (message, retryable) = match err {
        HttpSendError::ResponseBodyTooLarge { .. } => (
            format!("model endpoint response body exceeds {max_bytes} bytes"),
            false,
        ),
        HttpSendError::ResponseBodyTimeout { timeout_secs } => (
            format!("model endpoint response body timeout after {timeout_secs} seconds"),
            true,
        ),
        HttpSendError::ResponseHeaderTimeout { timeout_secs } => (
            format!("model endpoint response header timeout after {timeout_secs} seconds"),
            true,
        ),
        HttpSendError::Request(err) => (
            sanitized_external_network_error("response read failed", &err),
            true,
        ),
    };
    ExternalForwardError::new(
        AccountError {
            status: Some(status),
            message,
            retryable,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: None,
            raw_upstream_error: None,
        },
        outbound_model,
    )
}

#[cfg(test)]
pub(super) struct TestDispatchAfterPrepareGate {
    pub(super) prepared: tokio::sync::Barrier,
    pub(super) resume: tokio::sync::Barrier,
}

#[cfg(test)]
impl TestDispatchAfterPrepareGate {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            prepared: tokio::sync::Barrier::new(2),
            resume: tokio::sync::Barrier::new(2),
        })
    }
}

fn protocol_account_view(
    pool: &Account,
) -> crate::common::contracts::protocol_account::ProtocolAccountView<'_> {
    use crate::common::contracts::protocol_account::{
        ProtocolAccountView, ProtocolAuth, ProtocolHeaderProfile,
    };
    ProtocolAccountView {
        base_url: &pool.base_url,
        api_key: pool.api_key.as_deref(),
        auth: match pool.auth_type {
            AccountAuthType::Bearer => ProtocolAuth::Bearer,
            AccountAuthType::XApiKey => ProtocolAuth::ApiKeyHeader,
            AccountAuthType::XGoogApiKey => ProtocolAuth::GoogleApiKeyHeader,
            AccountAuthType::QueryKey => ProtocolAuth::ApiKeyQuery,
        },
        header_profile: match pool.header_profile {
            AccountHeaderProfile::Generic => ProtocolHeaderProfile::Generic,
            AccountHeaderProfile::AnthropicPassthrough => ProtocolHeaderProfile::NativePassthrough,
            AccountHeaderProfile::ClaudeCodeMimic => ProtocolHeaderProfile::CodeClientMimic,
        },
        append_beta_query: pool.append_beta_query,
    }
}

#[cfg(test)]
pub(super) fn account_models_url(base_url: &str) -> Result<Url, url::ParseError> {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .account_probe()
        .request_url(base_url, None)
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
pub(super) fn account_url(
    pool: &Account,
    endpoint: &str,
    config: &AccountsConfig,
) -> Result<Url, AccountError> {
    account_url_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        pool,
        endpoint,
        config,
    )
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
pub(super) fn account_url_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    pool: &Account,
    _endpoint: &str,
    config: &AccountsConfig,
) -> Result<Url, AccountError> {
    adapter.upstream_request().url(
        protocol_account_view(pool),
        crate::common::contracts::protocol_account::ProtocolPreparePolicy {
            protocol_error_cooldown_secs: config.protocol_error_cooldown_secs,
        },
    )
}

#[cfg(test)]
pub(super) fn account_probe_headers(pool: &Account) -> anyhow::Result<HeaderMap> {
    let protocol = crate::platform::adapter(crate::platform::Platform::Claude).account_probe();
    let mut headers = protocol
        .headers(protocol_account_view(pool))
        .map_err(|err| anyhow::anyhow!("{}", err.message))?;
    apply_account_header_overrides(&mut headers, &pool.header_overrides);
    protocol.finish_headers(&mut headers);
    Ok(headers)
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
pub(super) fn forward_headers(
    headers: &HeaderMap,
    pool: &Account,
    request_is_stream: bool,
) -> Result<HeaderMap, AccountError> {
    forward_headers_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        headers,
        pool,
        request_is_stream,
    )
}

#[allow(clippy::result_large_err)]
pub(super) fn forward_headers_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    headers: &HeaderMap,
    pool: &Account,
    request_is_stream: bool,
) -> Result<HeaderMap, AccountError> {
    let generic = if pool.header_profile == AccountHeaderProfile::Generic {
        forward_generic_headers(headers)
    } else {
        HeaderMap::new()
    };
    let mut out = adapter.upstream_request().headers(
        protocol_account_view(pool),
        headers,
        generic,
        request_is_stream,
    )?;
    apply_account_header_overrides(&mut out, &pool.header_overrides);
    Ok(out)
}

fn forward_generic_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if should_forward_header(name) {
            out.insert(name.clone(), value.clone());
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
pub(super) fn account_outbound_body(
    route: &DispatchRequest,
    pool: &Account,
) -> Result<Bytes, AccountError> {
    account_prepare_request(route, pool).map(|prepared| prepared.body)
}

#[allow(clippy::result_large_err)]
pub(super) fn account_prepare_request(
    route: &DispatchRequest,
    pool: &Account,
) -> Result<body_pipeline::PreparedExternalRequest, AccountError> {
    body_pipeline::prepare_request(route, pool)
}

pub fn normalize_account_model_mapping_rules(
    rules: Vec<ModelMappingRule>,
) -> Vec<ModelMappingRule> {
    model_pipeline::normalize_mapping_rules(rules)
}

pub(crate) fn apply_account_header_overrides(
    headers: &mut HeaderMap,
    overrides: &HashMap<String, String>,
) {
    for (name, value) in overrides {
        if account_header_override_blocked(name) {
            continue;
        }
        let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(header_value) = HeaderValue::from_str(value) else {
            continue;
        };
        headers.remove(&header_name);
        headers.insert(header_name, header_value);
    }
}

fn should_forward_header(name: &HeaderName) -> bool {
    let lower = name.as_str().to_ascii_lowercase();
    !crate::common::auth::is_downstream_credential_header(&lower)
        && !matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "content-length"
                | "transfer-encoding"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "upgrade"
                | "cookie"
                | "accept-encoding"
        )
}

/// Response headers relayed from an account upstream.
///
/// This is an allowlist: provider-specific headers (`server`, `cf-ray`, `x-amzn-*`, upstream
/// request ids, organization ids, ...) would fingerprint the serving channel, so only the content
/// headers needed to read the body and the standard retry hint pass. Upstream
/// `anthropic-ratelimit-*` headers describe the account's own quota, not this gateway's, so they
/// are dropped as well. Request ids are always replaced with this proxy's own ids afterwards.
fn should_forward_response_header(name: &HeaderName) -> bool {
    let lower = name.as_str().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "content-type" | "content-encoding" | "cache-control" | "retry-after" | "x-should-retry"
    )
}

pub(super) fn success_response_headers_look_like_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_ascii_lowercase().contains("text/html"))
        .unwrap_or(false)
}

pub(super) fn response_headers_look_like_sse(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .to_ascii_lowercase()
                .split(';')
                .next()
                .is_some_and(|content_type| content_type.trim() == "text/event-stream")
        })
        .unwrap_or(false)
}

pub(super) fn success_response_looks_like_html(headers: &HeaderMap, body: &[u8]) -> bool {
    if success_response_headers_look_like_html(headers) {
        return true;
    }
    let trimmed = body
        .iter()
        .copied()
        .skip_while(|byte| byte.is_ascii_whitespace())
        .take(64)
        .collect::<Vec<_>>();
    let prefix = String::from_utf8_lossy(&trimmed).to_ascii_lowercase();
    prefix.starts_with("<!doctype html") || prefix.starts_with("<html")
}

pub(super) fn sanitized_external_network_error(context: &str, err: &reqwest::Error) -> String {
    let kind = if err.is_timeout() {
        "timeout"
    } else if err.is_connect() {
        "connection error"
    } else if err.is_body() {
        "body error"
    } else if err.is_decode() {
        "decode error"
    } else if err.is_request() {
        "request error"
    } else {
        "network error"
    };
    format!("{context}: {kind}")
}

pub(super) fn success_error_body_protocol_error(
    _body: &Bytes,
    config: &AccountsConfig,
) -> AccountError {
    AccountError {
        status: Some(StatusCode::OK),
        message: "model endpoint returned an error envelope with a success status".to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((
            Duration::from_secs(config.server_error_cooldown_secs.max(1)),
            "server_error".to_string(),
        )),
        protocol_error: Some("success_error_envelope"),
        raw_upstream_error: None,
    }
}

pub(super) fn external_protocol_contamination_error(
    config: &AccountsConfig,
    adapter: &'static dyn crate::platform::PlatformAdapter,
) -> AccountError {
    AccountError {
        status: Some(StatusCode::OK),
        message: adapter
            .body_features()
            .protocol_contamination_detail()
            .to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: Some((
            Duration::from_secs(config.protocol_error_cooldown_secs.max(1)),
            "protocol_contamination".to_string(),
        )),
        protocol_error: None,
        raw_upstream_error: None,
    }
}

pub(super) fn success_protocol_error(
    headers: &HeaderMap,
    _body: Option<&Bytes>,
    config: &AccountsConfig,
    context: &str,
) -> AccountError {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase);
    let content_type_class = match content_type.as_deref() {
        Some(value) if value.contains("application/json") => "json",
        Some(value) if value.contains("text/event-stream") => "event_stream",
        Some(value) if value.contains("text/html") => "html",
        Some(_) => "other",
        None => "missing_or_invalid",
    };
    let message = format!("{context}; content_type_class={content_type_class}");
    AccountError {
        status: Some(StatusCode::OK),
        message,
        retryable: true,
        auto_disable_reason: Some("misconfigured_endpoint".to_string()),
        cooldown: Some((
            Duration::from_secs(config.protocol_error_cooldown_secs.max(1)),
            "misconfigured_endpoint".to_string(),
        )),
        protocol_error: Some("unexpected_response_shape"),
        raw_upstream_error: None,
    }
}

pub(super) fn apply_forwarded_response_headers(
    builder: &mut axum::http::response::Builder,
    headers: &HeaderMap,
    request_id: &str,
    adapter: &'static dyn crate::platform::PlatformAdapter,
) {
    let Some(out) = builder.headers_mut() else {
        return;
    };
    for (name, value) in headers {
        if should_forward_response_header(name) {
            out.insert(name.clone(), value.clone());
        }
    }
    adapter
        .error_renderer()
        .insert_request_id_headers(out, request_id);
}

pub(super) fn disable_proxy_buffering_for_stream_response(
    builder: &mut axum::http::response::Builder,
) {
    let Some(out) = builder.headers_mut() else {
        return;
    };
    out.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
}

#[cfg(test)]
pub(super) fn success_response_looks_like_error_body(body: &[u8]) -> bool {
    success_response_looks_like_error_body_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        body,
    )
}

pub(super) fn success_response_looks_like_error_body_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    body: &[u8],
) -> bool {
    adapter.error_classifier().success_body_is_error(body)
}

#[cfg(test)]
pub(crate) fn passthrough_test_prepare(
    route: &DispatchRequest,
    pool: &Account,
    headers: &HeaderMap,
) -> (Bytes, HeaderMap) {
    (
        account_prepare_request(route, pool).unwrap().body,
        forward_headers_with_adapter(route.ctx.adapter, headers, pool, false).unwrap(),
    )
}

impl DispatchManager {
    #[allow(clippy::result_large_err)]
    pub(super) fn prepare_forward_once(
        &self,
        pool: &Account,
        route: &DispatchRequest,
        config: &AccountsConfig,
    ) -> Result<PreparedExternalForwardRequest, ExternalForwardError> {
        let effective = pool.overrides.merge(config);
        let config = &effective;
        let mut prepared = account_prepare_request(route, pool)?;
        let url = route.ctx.adapter.upstream_request().url_for_request(
            protocol_account_view(pool),
            crate::common::contracts::protocol_account::ProtocolPreparePolicy {
                protocol_error_cooldown_secs: config.protocol_error_cooldown_secs,
            },
            &route.ctx.facts,
            prepared.outbound_model.as_deref(),
        )?;
        let mut headers = forward_headers_with_adapter(
            route.ctx.adapter,
            &route.headers,
            pool,
            route.is_stream(),
        )?;
        prepared.body = route.ctx.adapter.upstream_request().finalize(
            protocol_account_view(pool),
            &mut headers,
            prepared.body,
        );
        if pool.overrides.degrade_document_blocks == Some(true) {
            prepared.body = crate::platform::registry::compat::degrade_documents(prepared.body);
        }
        let seed_identity = pool
            .overrides
            .seed_identity_prompt
            .unwrap_or(config.seed_identity_prompt);
        if seed_identity {
            prepared.body = crate::platform::registry::compat::seed_identity_prompt(prepared.body);
        }
        if pool.overrides.flatten_system_prompt == Some(true) {
            prepared.body = crate::platform::registry::compat::flatten_system_prompt(prepared.body);
        }
        if let Some(rules) = pool.overrides.model_min_max_tokens.as_deref()
            && let Some(floor) = crate::platform::registry::compat::min_max_tokens_for(
                rules,
                prepared.outbound_model.as_deref(),
            )
        {
            prepared.body =
                crate::platform::registry::compat::apply_min_max_tokens(prepared.body, floor);
        }
        if !headers.contains_key(header::CONTENT_TYPE) {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
        }
        let outbound_model = prepared.outbound_model.clone();
        let outbound_body = prepared.body.clone();
        let known_tool_names = external_route_known_tool_names(route);
        let client = self.client_for_pool(pool, config).map_err(|err| {
            ExternalForwardError::new(
                AccountError {
                    status: None,
                    message: err.to_string(),
                    retryable: false,
                    auto_disable_reason: None,
                    cooldown: None,
                    protocol_error: None,
                    raw_upstream_error: None,
                },
                None,
            )
        })?;
        let mut request = client.post(url).headers(headers).body(prepared.body);
        if let Some(timeout) = external_request_send_timeout(route, config) {
            request = request.timeout(timeout);
        }
        let response_body_timeout_secs = external_response_body_timeout_secs(route, config);
        Ok(PreparedExternalForwardRequest {
            request,
            outbound_model,
            outbound_body,
            known_tool_names,
            response_body_timeout_secs,
        })
    }

    /// 账号转发使用的 HTTP 客户端：按账号的 wire/TLS profile 与代理（账号级优先，否则全局
    /// `transport_proxy_*`）选择或构建。管理端的模型发现与账号测试也走这里，保证和真实转发一致。
    pub(crate) fn client_for_pool(
        &self,
        pool: &Account,
        config: &AccountsConfig,
    ) -> anyhow::Result<reqwest::Client> {
        let proxy_url = pool
            .proxy_url
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .or(config.transport_proxy_url.as_deref());
        if let Some(proxy_url) = proxy_url {
            let key = format!(
                "{}:{}:{proxy_url}:{:?}:{:?}",
                pool.wire_profile.as_str(),
                pool.tls_profile.as_str(),
                config.transport_proxy_username,
                config.transport_proxy_password
            );
            let mut cache = self.proxy_clients.lock();
            if let Some(client) = cache.get(&key) {
                return Ok(client.clone());
            }
            let proxy_config = crate::http_client::ProxyConfig::new(proxy_url);
            let mut proxy = reqwest::Proxy::all(&proxy_config.url)?;
            if pool
                .proxy_url
                .as_deref()
                .filter(|url| !url.trim().is_empty())
                .is_none()
            {
                if let (Some(username), Some(password)) = (
                    &config.transport_proxy_username,
                    &config.transport_proxy_password,
                ) {
                    proxy = proxy.basic_auth(username, password);
                }
            }
            let mut builder = reqwest::Client::builder().proxy(proxy);
            if pool.wire_profile == AccountWireProfile::Http1TitleCase {
                builder = builder.http1_only().http1_title_case_headers();
            }
            if pool.tls_profile == AccountTlsProfile::NativeTls {
                builder = apply_account_native_tls_profile(builder);
            }
            let client = builder.build()?;
            if cache.len() >= 256 {
                cache.clear();
            }
            cache.insert(key, client.clone());
            return Ok(client);
        }
        Ok(match (pool.wire_profile, pool.tls_profile) {
            (AccountWireProfile::Default, AccountTlsProfile::Default) => self.client.clone(),
            (AccountWireProfile::Http1TitleCase, AccountTlsProfile::Default) => {
                self.http1_title_case_client.clone()
            }
            (AccountWireProfile::Default, AccountTlsProfile::NativeTls) => {
                self.native_tls_client.clone()
            }
            (AccountWireProfile::Http1TitleCase, AccountTlsProfile::NativeTls) => {
                self.native_tls_http1_title_case_client.clone()
            }
        })
    }

    #[cfg(test)]
    pub(super) fn set_dispatch_after_prepare_gate(&self, gate: Arc<TestDispatchAfterPrepareGate>) {
        *self.dispatch_after_prepare_gate.lock() = Some(gate);
    }

    #[cfg(test)]
    pub(super) async fn wait_at_dispatch_after_prepare_gate(&self) {
        let gate = self.dispatch_after_prepare_gate.lock().take();
        if let Some(gate) = gate {
            gate.prepared.wait().await;
            gate.resume.wait().await;
        }
    }
}
