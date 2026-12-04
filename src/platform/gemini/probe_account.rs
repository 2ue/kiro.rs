#![expect(
    clippy::result_large_err,
    reason = "Account probes pass the shared UpstreamFailure value contract unchanged"
)]

use axum::http::{HeaderMap, Method, header};
use bytes::Bytes;
use serde_json::{Value, json};
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::ProtocolAccountView;

pub(crate) fn request_url(
    account: ProtocolAccountView<'_>,
    model: Option<&str>,
) -> Result<Url, UpstreamFailure> {
    match model {
        Some(model) => {
            let model = super::models::normalize(model);
            super::upstream::build_request_url(
                account,
                "v1beta",
                &model,
                "generateContent",
                &[],
                false,
            )
        }
        None => super::upstream::build_models_url(account),
    }
}

pub(crate) fn headers(account: ProtocolAccountView<'_>) -> Result<HeaderMap, UpstreamFailure> {
    let mut headers = super::upstream::account_headers(account, HeaderMap::new())?;
    finish_headers(&mut headers);
    Ok(headers)
}

pub(crate) fn finish_headers(headers: &mut HeaderMap) {
    super::upstream::ensure_json_content_type(headers);
    if !headers.contains_key(header::ACCEPT) {
        headers.insert(
            header::ACCEPT,
            axum::http::HeaderValue::from_static("application/json"),
        );
    }
}

pub(crate) fn test_body(prompt: &str) -> (Method, Bytes) {
    (
        Method::POST,
        Bytes::from(
            json!({
                "contents": [{"role": "user", "parts": [{"text": prompt}]}],
                "generationConfig": {"maxOutputTokens": 8}
            })
            .to_string(),
        ),
    )
}

pub(crate) fn parse_discovered(response: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(response) else {
        return Vec::new();
    };
    let Some(models) = value.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut discovered = std::collections::BTreeSet::new();
    for model in models {
        if !model
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            .is_some_and(|methods| {
                methods
                    .iter()
                    .any(|method| method.as_str() == Some("generateContent"))
            })
        {
            continue;
        }
        let Some(name) = model.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.strip_prefix("models/").unwrap_or(name);
        if !name.is_empty() && !name.contains('/') && !name.chars().any(char::is_control) {
            discovered.insert(name.to_string());
        }
    }
    discovered.into_iter().collect()
}

pub(crate) fn parse_test_response(response: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(response).ok()?;
    let mut text = String::new();
    for part in value
        .get("candidates")?
        .as_array()?
        .first()?
        .get("content")?
        .get("parts")?
        .as_array()?
    {
        if part.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(part) = part.get("text").and_then(Value::as_str) {
            text.push_str(part);
        }
    }
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
#[path = "tests/probe_account.rs"]
mod tests;

pub(crate) struct GeminiAccountProbe;
impl crate::platform::probe_account::AccountProbe for GeminiAccountProbe {
    // 加到真实 GeminiAccountProbe impl；不重写其URL、headers或parse实现。
    fn test_model(
        &self,
        explicit: Option<&str>,
        supported: &[String],
        seed_models: &[crate::common::contracts::models::ModelCapabilityItem],
    ) -> Result<Option<String>, &'static str> {
        let candidate = explicit
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| supported.first().map(String::as_str))
            .or_else(|| {
                seed_models
                    .iter()
                    .find(|item| item.platform == crate::platform::Platform::Gemini)
                    .map(|item| item.model.as_str())
            })
            .ok_or(
                "Gemini 账号测试需要指定模型、配置 supportedModels，或提供真实 Gemini 内置目录",
            )?;
        let model = super::models::normalize(candidate);
        if model.is_empty()
            || model.contains('*')
            || model.contains('/')
            || model.contains(':')
            || model.chars().any(char::is_whitespace)
            || model.chars().any(char::is_control)
        {
            return Err("Gemini 账号测试模型必须是具体模型 ID");
        }
        Ok(Some(model))
    }

    fn request_url(&self, base_url: &str, model: Option<&str>) -> Result<Url, url::ParseError> {
        let account = ProtocolAccountView {
            base_url,
            api_key: None,
            auth: crate::common::contracts::protocol_account::ProtocolAuth::GoogleApiKeyHeader,
            header_profile:
                crate::common::contracts::protocol_account::ProtocolHeaderProfile::Generic,
            append_beta_query: false,
        };
        // The account-aware method below is the only production entrypoint.
        let _ = (account, model);
        Err(url::ParseError::RelativeUrlWithoutBase)
    }
    fn request_url_for_account(
        &self,
        account: ProtocolAccountView<'_>,
        model: Option<&str>,
    ) -> Result<Url, UpstreamFailure> {
        request_url(account, model)
    }
    fn headers(&self, account: ProtocolAccountView<'_>) -> Result<HeaderMap, UpstreamFailure> {
        headers(account)
    }
    fn finish_headers(&self, headers: &mut HeaderMap) {
        finish_headers(headers)
    }
    fn test_body(&self, _model: &str, prompt: &str) -> (Method, Bytes) {
        test_body(prompt)
    }
    fn parse_discovered(&self, response_text: &str) -> Vec<String> {
        parse_discovered(response_text)
    }
    fn parse_test_response(&self, response_text: &str) -> Option<String> {
        parse_test_response(response_text)
    }
}
