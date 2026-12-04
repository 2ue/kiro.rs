#![expect(
    clippy::result_large_err,
    reason = "The upstream adapter passes the shared UpstreamFailure value contract unchanged"
)]

use std::collections::BTreeMap;
use std::ops::Range;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use bytes::Bytes;
use serde::Deserialize;
use serde::de::IgnoredAny;
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::{
    ProtocolAccountView, ProtocolAuth, ProtocolPreparePolicy,
};
use crate::platform::request::UpstreamRequestAdapter;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiUpstreamRequest;

pub(crate) fn build_request_url(
    account: ProtocolAccountView<'_>,
    version: &str,
    model: &str,
    action: &str,
    downstream_query: &[(String, String)],
    stream: bool,
) -> Result<Url, UpstreamFailure> {
    if !matches!(version, "v1" | "v1beta")
        || !matches!(
            action,
            "generateContent" | "streamGenerateContent" | "countTokens"
        )
        || stream != (action == "streamGenerateContent")
        || model.is_empty()
    {
        return Err(invalid_request("invalid request endpoint context"));
    }
    let suffix = format!("models/{}:{action}", encode_path_segment(model));
    let mut url = versioned_url(account.base_url, version, &suffix)?;
    merge_query(&mut url, account, downstream_query, stream)?;
    Ok(url)
}

pub(crate) fn build_models_url(account: ProtocolAccountView<'_>) -> Result<Url, UpstreamFailure> {
    let mut url = versioned_url(account.base_url, "v1beta", "models")?;
    merge_query(&mut url, account, &[], false)?;
    Ok(url)
}

fn versioned_url(base: &str, version: &str, suffix: &str) -> Result<Url, UpstreamFailure> {
    let mut url = Url::parse(base.trim()).map_err(|_| invalid_endpoint())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(invalid_endpoint());
    }
    url.set_fragment(None);
    let base_path = url.path().trim_end_matches('/');
    let last_segment = base_path.rsplit('/').next().unwrap_or_default();
    let path =
        if last_segment.eq_ignore_ascii_case("v1") || last_segment.eq_ignore_ascii_case("v1beta") {
            format!("{base_path}/{suffix}")
        } else {
            format!("{base_path}/{version}/{suffix}")
        };
    url.set_path(&path);
    Ok(url)
}

fn merge_query(
    url: &mut Url,
    account: ProtocolAccountView<'_>,
    downstream_query: &[(String, String)],
    stream: bool,
) -> Result<(), UpstreamFailure> {
    validate_auth(account)?;
    let mut pairs: BTreeMap<String, String> = url.query_pairs().into_owned().collect();
    for (name, value) in downstream_query {
        if name != "key" && name != "alt" {
            pairs.insert(name.clone(), value.clone());
        }
    }
    if stream {
        pairs.insert("alt".to_string(), "sse".to_string());
    }
    if account.auth == ProtocolAuth::ApiKeyQuery {
        pairs.insert("key".to_string(), account_key(account)?.to_string());
    }
    url.set_query(None);
    if !pairs.is_empty() {
        url.query_pairs_mut().extend_pairs(pairs);
    }
    Ok(())
}

fn encode_path_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    encoded
}

pub(crate) fn prepare_body(
    body: &Bytes,
    requested_model: Option<&str>,
    outbound_model: Option<&str>,
) -> Result<Bytes, UpstreamFailure> {
    validate_request_body(body)?;
    let Some(outbound_model) = outbound_model.filter(|model| Some(*model) != requested_model)
    else {
        return Ok(body.clone());
    };
    let Some(span) = top_level_model_span(body)? else {
        return Ok(body.clone());
    };
    let replacement = serde_json::to_vec(&format!("models/{outbound_model}"))
        .map_err(|_| invalid_request("invalid mapped model"))?;
    let mut result = Vec::with_capacity(body.len() - span.len() + replacement.len());
    result.extend_from_slice(&body[..span.start]);
    result.extend_from_slice(&replacement);
    result.extend_from_slice(&body[span.end..]);
    Ok(Bytes::from(result))
}

pub(crate) fn validate_request_body(body: &[u8]) -> Result<(), UpstreamFailure> {
    let index = skip_whitespace(body, 0);
    if body.get(index) != Some(&b'{') {
        return Err(invalid_request("request body must be a JSON object"));
    }
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    IgnoredAny::deserialize(&mut deserializer)
        .and_then(|_| deserializer.end())
        .map_err(|_| invalid_request("request body must be a JSON object"))?;
    Ok(())
}

fn top_level_model_span(body: &[u8]) -> Result<Option<Range<usize>>, UpstreamFailure> {
    let mut index = skip_whitespace(body, 0) + 1;
    let mut model = None;
    loop {
        index = skip_whitespace(body, index);
        if body.get(index) == Some(&b'}') {
            return Ok(model);
        }
        let key_end = string_end(body, index).ok_or_else(invalid_body)?;
        let key: String =
            serde_json::from_slice(&body[index..key_end]).map_err(|_| invalid_body())?;
        index = skip_whitespace(body, key_end);
        if body.get(index) != Some(&b':') {
            return Err(invalid_body());
        }
        let value_start = skip_whitespace(body, index + 1);
        let value_end = value_end(body, value_start).ok_or_else(invalid_body)?;
        if key == "model" {
            model = (body.get(value_start) == Some(&b'"')).then_some(value_start..value_end);
        }
        index = skip_whitespace(body, value_end);
        match body.get(index) {
            Some(b',') => index += 1,
            Some(b'}') => return Ok(model),
            _ => return Err(invalid_body()),
        }
    }
}

fn value_end(body: &[u8], start: usize) -> Option<usize> {
    match body.get(start)? {
        b'"' => string_end(body, start),
        b'{' | b'[' => {
            let mut depth = 1usize;
            let mut index = start + 1;
            while let Some(byte) = body.get(index) {
                match byte {
                    b'"' => index = string_end(body, index)?,
                    b'{' | b'[' => {
                        depth += 1;
                        index += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        index += 1;
                        if depth == 0 {
                            return Some(index);
                        }
                    }
                    _ => index += 1,
                }
            }
            None
        }
        _ => {
            let mut index = start;
            while body.get(index).is_some_and(|byte| {
                !byte.is_ascii_whitespace() && !matches!(byte, b',' | b'}' | b']')
            }) {
                index += 1;
            }
            Some(index)
        }
    }
}

fn string_end(body: &[u8], start: usize) -> Option<usize> {
    if body.get(start) != Some(&b'"') {
        return None;
    }
    let mut index = start + 1;
    while let Some(byte) = body.get(index) {
        match byte {
            b'\\' => index += 2,
            b'"' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

fn skip_whitespace(body: &[u8], start: usize) -> usize {
    let mut index = start;
    while body.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

pub(crate) fn account_headers(
    account: ProtocolAccountView<'_>,
    mut filtered: HeaderMap,
) -> Result<HeaderMap, UpstreamFailure> {
    validate_auth(account)?;
    filtered.remove(header::AUTHORIZATION);
    filtered.remove("x-api-key");
    filtered.remove("x-goog-api-key");
    let key = account_key(account)?;
    let (name, value) = match account.auth {
        ProtocolAuth::GoogleApiKeyHeader => ("x-goog-api-key", key.to_string()),
        ProtocolAuth::Bearer => ("authorization", format!("Bearer {key}")),
        ProtocolAuth::ApiKeyQuery => return Ok(filtered),
        ProtocolAuth::ApiKeyHeader => return Err(invalid_auth()),
    };
    let mut value = HeaderValue::from_str(&value).map_err(|_| invalid_auth())?;
    value.set_sensitive(true);
    filtered.insert(name, value);
    Ok(filtered)
}

pub(crate) fn ensure_json_content_type(headers: &mut HeaderMap) {
    if !headers.contains_key(header::CONTENT_TYPE) {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }
}

fn account_key<'a>(account: ProtocolAccountView<'a>) -> Result<&'a str, UpstreamFailure> {
    account
        .api_key
        .filter(|key| !key.is_empty())
        .ok_or_else(invalid_auth)
}

fn validate_auth(account: ProtocolAccountView<'_>) -> Result<(), UpstreamFailure> {
    if account.auth == ProtocolAuth::ApiKeyHeader {
        return Err(invalid_auth());
    }
    account_key(account)?;
    Ok(())
}

fn invalid_body() -> UpstreamFailure {
    invalid_request("request body must be a JSON object")
}

fn invalid_request(message: &str) -> UpstreamFailure {
    UpstreamFailure {
        status: Some(StatusCode::BAD_REQUEST),
        message: message.to_string(),
        retryable: false,
        auto_disable_reason: None,
        cooldown: None,
        protocol_error: None,
        raw_upstream_error: None,
    }
}

fn invalid_auth() -> UpstreamFailure {
    UpstreamFailure {
        status: None,
        message:
            "account authentication does not match request protocol or contains an invalid key"
                .into(),
        retryable: true,
        auto_disable_reason: Some("auth_error".into()),
        cooldown: None,
        protocol_error: None,
        raw_upstream_error: None,
    }
}

fn invalid_endpoint() -> UpstreamFailure {
    UpstreamFailure {
        status: None,
        message: "model endpoint URL is invalid".into(),
        retryable: true,
        auto_disable_reason: Some("misconfigured_endpoint".into()),
        cooldown: None,
        protocol_error: None,
        raw_upstream_error: None,
    }
}

impl UpstreamRequestAdapter for GeminiUpstreamRequest {
    fn non_stream_success_is_valid(&self, headers: &HeaderMap, body: &[u8]) -> bool {
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("json"))
            && serde_json::from_slice::<serde_json::Value>(body)
                .ok()
                .is_some_and(|value| {
                    value.is_object()
                        && !value.get("error").is_some_and(serde_json::Value::is_object)
                        && ["candidates", "promptFeedback", "usageMetadata"]
                            .iter()
                            .any(|key| value.get(*key).is_some())
                })
    }
    // 放入现 GeminiUpstreamRequest impl 中。
    fn url_for_request(
        &self,
        account: ProtocolAccountView<'_>,
        _policy: ProtocolPreparePolicy,
        facts: &crate::common::contracts::facts::RequestFacts,
        outbound_model: Option<&str>,
    ) -> Result<Url, UpstreamFailure> {
        let cache = super::request_cache::source(facts.platform_cache.as_ref())
            .ok_or_else(|| invalid_request("missing request endpoint context"))?;
        let model = outbound_model
            .or(cache.endpoint.requested_model.as_deref())
            .ok_or_else(|| invalid_request("missing request model"))?;
        let action = if cache.endpoint.stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        build_request_url(
            account,
            cache.endpoint.version.as_str(),
            model,
            action,
            &cache.downstream_query,
            cache.endpoint.stream,
        )
    }

    fn prepare_body(
        &self,
        body: &Bytes,
        requested_model: Option<&str>,
        outbound_model: Option<&str>,
    ) -> Result<Bytes, UpstreamFailure> {
        prepare_body(body, requested_model, outbound_model)
    }

    fn url(
        &self,
        _account: ProtocolAccountView<'_>,
        _policy: ProtocolPreparePolicy,
    ) -> Result<Url, UpstreamFailure> {
        Err(UpstreamFailure {
            status: None,
            message: "request endpoint context is required".into(),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: None,
            raw_upstream_error: None,
        })
    }

    fn headers(
        &self,
        account: ProtocolAccountView<'_>,
        _downstream: &HeaderMap,
        generic_filtered: HeaderMap,
        _request_is_stream: bool,
    ) -> Result<HeaderMap, UpstreamFailure> {
        account_headers(account, generic_filtered)
    }

    fn finalize(
        &self,
        _account: ProtocolAccountView<'_>,
        headers_after_overrides: &mut HeaderMap,
        body: Bytes,
    ) -> Bytes {
        ensure_json_content_type(headers_after_overrides);
        body
    }
}

#[cfg(test)]
#[path = "tests/upstream.rs"]
mod tests;
