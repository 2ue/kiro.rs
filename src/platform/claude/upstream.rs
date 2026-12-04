//! Claude 上游 URL、请求头画像和发送前兼容处理。

use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use bytes::Bytes;
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::{
    ProtocolAccountView, ProtocolAuth, ProtocolHeaderProfile, ProtocolPreparePolicy,
};
use crate::common::url::append_or_replace_query_pair;
use crate::platform::request::UpstreamRequestAdapter;

use super::body::rewrite_upstream_cache_ttl_5m;
use super::features::body_patch::BodyPatchSet;

pub(super) fn account_models_url(base_url: &str) -> Result<Url, url::ParseError> {
    let mut base = base_url.trim().trim_end_matches('/').to_string();
    if base_url_ends_with_v1(&base) {
        base.push_str("/models");
    } else {
        base.push_str("/v1/models");
    }
    Url::parse(&base)
}

pub(super) fn account_messages_url(base_url: &str) -> Result<Url, url::ParseError> {
    let mut base = base_url.trim().trim_end_matches('/').to_string();
    if base_url_ends_with_v1(&base) {
        base.push_str("/messages");
    } else {
        base.push_str("/v1/messages");
    }
    Url::parse(&base)
}

fn base_url_ends_with_v1(base: &str) -> bool {
    Url::parse(base)
        .ok()
        .map(|url| {
            url.path()
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .is_some_and(|segment| segment.eq_ignore_ascii_case("v1"))
        })
        .unwrap_or_else(|| {
            base.trim_end_matches('/')
                .rsplit('/')
                .next()
                .is_some_and(|segment| segment.eq_ignore_ascii_case("v1"))
        })
}

fn forward_anthropic_passthrough_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if should_forward_anthropic_header(name) {
            out.insert(resolve_anthropic_wire_header_name(name), value.clone());
        }
    }
    out
}

fn claude_code_mimic_headers(request_is_stream: bool) -> HeaderMap {
    let mut out = HeaderMap::new();
    for &(name, value) in CLAUDE_CODE_MIMIC_HEADERS {
        out.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    out.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    if request_is_stream {
        out.insert(
            HeaderName::from_static("x-stainless-helper-method"),
            HeaderValue::from_static("stream"),
        );
    }
    out.insert(
        HeaderName::from_static("x-client-request-id"),
        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("00000000-0000-4000-8000-000000000000")),
    );
    out.insert(
        HeaderName::from_static("anthropic-beta"),
        HeaderValue::from_static(CLAUDE_CODE_MIMIC_BETA_HEADER),
    );
    out
}

fn should_forward_anthropic_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "accept"
            | "x-stainless-retry-count"
            | "x-stainless-timeout"
            | "x-stainless-lang"
            | "x-stainless-package-version"
            | "x-stainless-os"
            | "x-stainless-arch"
            | "x-stainless-runtime"
            | "x-stainless-runtime-version"
            | "x-stainless-helper-method"
            | "anthropic-dangerous-direct-browser-access"
            | "anthropic-version"
            | "x-app"
            | "anthropic-beta"
            | "accept-language"
            | "sec-fetch-mode"
            | "user-agent"
            | "content-type"
            | "x-claude-code-session-id"
            | "x-client-request-id"
    )
}

fn resolve_anthropic_wire_header_name(name: &HeaderName) -> HeaderName {
    match name.as_str().to_ascii_lowercase().as_str() {
        "x-stainless-retry-count" => HeaderName::from_static("x-stainless-retry-count"),
        "x-stainless-timeout" => HeaderName::from_static("x-stainless-timeout"),
        "x-stainless-lang" => HeaderName::from_static("x-stainless-lang"),
        "x-stainless-package-version" => HeaderName::from_static("x-stainless-package-version"),
        "x-stainless-os" => HeaderName::from_static("x-stainless-os"),
        "x-stainless-arch" => HeaderName::from_static("x-stainless-arch"),
        "x-stainless-runtime" => HeaderName::from_static("x-stainless-runtime"),
        "x-stainless-runtime-version" => HeaderName::from_static("x-stainless-runtime-version"),
        "x-stainless-helper-method" => HeaderName::from_static("x-stainless-helper-method"),
        "anthropic-dangerous-direct-browser-access" => {
            HeaderName::from_static("anthropic-dangerous-direct-browser-access")
        }
        "anthropic-version" => HeaderName::from_static("anthropic-version"),
        "anthropic-beta" => HeaderName::from_static("anthropic-beta"),
        "x-app" => HeaderName::from_static("x-app"),
        "x-claude-code-session-id" => HeaderName::from_static("x-claude-code-session-id"),
        "x-client-request-id" => HeaderName::from_static("x-client-request-id"),
        "content-type" => header::CONTENT_TYPE,
        "user-agent" => header::USER_AGENT,
        "accept" => header::ACCEPT,
        "accept-language" => HeaderName::from_static("accept-language"),
        "sec-fetch-mode" => HeaderName::from_static("sec-fetch-mode"),
        _ => name.clone(),
    }
}

fn sanitize_anthropic_body_for_beta_header(body: &Bytes, headers: &HeaderMap) -> Bytes {
    const CONTEXT_MANAGEMENT_BETA: &str = "context-management-2025-06-27";
    let beta = headers
        .get(HeaderName::from_static("anthropic-beta"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if beta
        .split(',')
        .any(|token| token.trim() == CONTEXT_MANAGEMENT_BETA)
    {
        return body.clone();
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return body.clone();
    };
    if value.get("context_management").is_none() {
        return body.clone();
    }
    let mut patches = BodyPatchSet::default();
    patches.remove("/context_management", "beta_compat");
    patches.apply(body)
}

fn sync_claude_code_session_header(headers: &mut HeaderMap, body: &[u8]) {
    let session_header = HeaderName::from_static("x-claude-code-session-id");
    if !headers.contains_key(&session_header) {
        return;
    }
    let Some(session_id) = extract_metadata_session_id_from_body(body) else {
        return;
    };
    let Ok(value) = HeaderValue::from_str(&session_id) else {
        return;
    };
    headers.insert(session_header, value);
}

fn extract_metadata_session_id_from_body(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let user_id = value
        .get("metadata")
        .and_then(|metadata| metadata.get("user_id"))
        .and_then(|user_id| user_id.as_str())?;
    extract_session_id_from_metadata_user_id(user_id)
}

fn extract_session_id_from_metadata_user_id(user_id: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(user_id) {
        if let Some(session_id) = value.get("session_id").and_then(|value| value.as_str()) {
            if uuid::Uuid::parse_str(session_id).is_ok() {
                return Some(session_id.to_string());
            }
        }
    }
    let pos = user_id.find("session_")?;
    let session = user_id.get(pos + "session_".len()..)?;
    let uuid = session.get(..36)?;
    uuid::Uuid::parse_str(uuid).ok()?;
    Some(uuid.to_string())
}

const CLAUDE_CODE_MIMIC_BETA_HEADER: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,prompt-caching-scope-2026-01-05,effort-2025-11-24,context-management-2025-06-27,extended-cache-ttl-2025-04-11";
const CLAUDE_CODE_MIMIC_HEADERS: &[(&str, &str)] = &[
    ("user-agent", "claude-cli/2.1.161 (external, cli)"),
    ("x-stainless-lang", "js"),
    ("x-stainless-package-version", "0.94.0"),
    ("x-stainless-os", "Linux"),
    ("x-stainless-arch", "arm64"),
    ("x-stainless-runtime", "node"),
    ("x-stainless-runtime-version", "v24.3.0"),
    ("x-stainless-retry-count", "0"),
    ("x-stainless-timeout", "600"),
    ("x-app", "cli"),
    ("anthropic-dangerous-direct-browser-access", "true"),
];

impl UpstreamRequestAdapter for super::ClaudeAdapter {
    fn prepare_body(
        &self,
        body: &Bytes,
        requested_model: Option<&str>,
        outbound_model: Option<&str>,
    ) -> Result<Bytes, UpstreamFailure> {
        let mut patches = BodyPatchSet::default();
        if let Some(model) = outbound_model.filter(|model| Some(*model) != requested_model) {
            patches.set("/model", serde_json::Value::from(model), "model_mapping");
        }
        rewrite_upstream_cache_ttl_5m(&patches.apply(body)).map_err(|error| UpstreamFailure {
            status: Some(StatusCode::BAD_REQUEST),
            message: format!("invalid upstream cache TTL request body: {error}"),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: None,
            raw_upstream_error: None,
        })
    }

    fn url(
        &self,
        account: ProtocolAccountView<'_>,
        policy: ProtocolPreparePolicy,
    ) -> Result<Url, UpstreamFailure> {
        let mut url = account_messages_url(account.base_url).map_err(|err| UpstreamFailure {
            status: None,
            message: format!("model endpoint URL is invalid: {}", err),
            retryable: true,
            auto_disable_reason: Some("misconfigured_endpoint".to_string()),
            cooldown: Some((
                Duration::from_secs(policy.protocol_error_cooldown_secs.max(1)),
                "misconfigured_endpoint".to_string(),
            )),
            protocol_error: None,
            raw_upstream_error: None,
        })?;
        if account.append_beta_query || uses_native_header_policy(account.header_profile) {
            append_or_replace_query_pair(&mut url, "beta", "true");
        }
        Ok(url)
    }

    fn headers(
        &self,
        account: ProtocolAccountView<'_>,
        downstream: &HeaderMap,
        generic_filtered: HeaderMap,
        request_is_stream: bool,
    ) -> Result<HeaderMap, UpstreamFailure> {
        let mut out = match account.header_profile {
            ProtocolHeaderProfile::Generic => generic_filtered,
            ProtocolHeaderProfile::NativePassthrough => {
                forward_anthropic_passthrough_headers(downstream)
            }
            ProtocolHeaderProfile::CodeClientMimic => claude_code_mimic_headers(request_is_stream),
        };
        if !out.contains_key(HeaderName::from_static("anthropic-version")) {
            out.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static("2023-06-01"),
            );
        }
        match account.auth {
            ProtocolAuth::Bearer => {
                let key = account.api_key.unwrap_or_default();
                let value = HeaderValue::from_str(&format!("Bearer {}", key)).map_err(|err| {
                    UpstreamFailure {
                        status: None,
                        message: format!("model endpoint auth header invalid: {}", err),
                        retryable: true,
                        auto_disable_reason: Some("auth_error".to_string()),
                        cooldown: Some((Duration::from_secs(10), "auth_error".to_string())),
                        protocol_error: None,
                        raw_upstream_error: None,
                    }
                })?;
                out.insert(header::AUTHORIZATION, value);
            }
            ProtocolAuth::ApiKeyHeader => {
                let key = account.api_key.unwrap_or_default();
                let value = HeaderValue::from_str(key).map_err(|err| UpstreamFailure {
                    status: None,
                    message: format!("model endpoint x-api-key invalid: {}", err),
                    retryable: true,
                    auto_disable_reason: Some("auth_error".to_string()),
                    cooldown: Some((Duration::from_secs(10), "auth_error".to_string())),
                    protocol_error: None,
                    raw_upstream_error: None,
                })?;
                out.insert(HeaderName::from_static("x-api-key"), value);
            }
            ProtocolAuth::GoogleApiKeyHeader | ProtocolAuth::ApiKeyQuery => {
                return Err(UpstreamFailure {
                    status: None,
                    message: "account authentication does not match request protocol".to_string(),
                    retryable: false,
                    auto_disable_reason: None,
                    cooldown: None,
                    protocol_error: None,
                    raw_upstream_error: None,
                });
            }
        }
        Ok(out)
    }

    fn finalize(
        &self,
        account: ProtocolAccountView<'_>,
        headers_after_overrides: &mut HeaderMap,
        mut body: Bytes,
    ) -> Bytes {
        if uses_native_header_policy(account.header_profile) {
            body = sanitize_anthropic_body_for_beta_header(&body, headers_after_overrides);
            sync_claude_code_session_header(headers_after_overrides, &body);
        }
        body
    }
}

pub(super) fn uses_native_header_policy(profile: ProtocolHeaderProfile) -> bool {
    matches!(
        profile,
        ProtocolHeaderProfile::NativePassthrough | ProtocolHeaderProfile::CodeClientMimic
    )
}

#[cfg(test)]
pub(crate) mod test_support {
    use axum::http::HeaderMap;
    use bytes::Bytes;

    pub(crate) const CLAUDE_CODE_MIMIC_BETA_HEADER: &str = super::CLAUDE_CODE_MIMIC_BETA_HEADER;

    pub(crate) fn sanitize_anthropic_body_for_beta_header(
        body: &Bytes,
        headers: &HeaderMap,
    ) -> Bytes {
        super::sanitize_anthropic_body_for_beta_header(body, headers)
    }

    pub(crate) fn sync_claude_code_session_header(headers: &mut HeaderMap, body: &[u8]) {
        super::sync_claude_code_session_header(headers, body);
    }
}
