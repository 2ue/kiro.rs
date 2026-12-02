use axum::http::{HeaderMap, HeaderValue, Method, header};
use bytes::Bytes;
use serde_json::{Value, json};
use url::Url;

use crate::common::contracts::errors::UpstreamFailure;
use crate::common::contracts::protocol_account::ProtocolAccountView;
use crate::platform::probe_account::AccountProbe;
use crate::platform::request::UpstreamRequestAdapter;

impl AccountProbe for super::ClaudeAdapter {
    fn request_url(&self, base_url: &str, model: Option<&str>) -> Result<Url, url::ParseError> {
        if model.is_some() {
            super::upstream::account_messages_url(base_url)
        } else {
            super::upstream::account_models_url(base_url)
        }
    }
    fn headers(&self, account: ProtocolAccountView<'_>) -> Result<HeaderMap, UpstreamFailure> {
        UpstreamRequestAdapter::headers(self, account, &HeaderMap::new(), HeaderMap::new(), false)
    }
    fn finish_headers(&self, headers_after_overrides: &mut HeaderMap) {
        if !headers_after_overrides.contains_key(header::ACCEPT) {
            headers_after_overrides
                .insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        }
        if !headers_after_overrides.contains_key(header::CONTENT_TYPE) {
            headers_after_overrides.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
        }
    }
    fn test_body(&self, model: &str, prompt: &str) -> (Method, Bytes) {
        (
            Method::POST,
            Bytes::from(
                json!({
                    "model": model,
                    "max_tokens": 32,
                    "messages": [{"role": "user", "content": prompt}],
                    "stream": false
                })
                .to_string(),
            ),
        )
    }
    fn parse_discovered(&self, response_text: &str) -> Vec<String> {
        extract_model_ids_from_models_response(response_text)
    }
    fn parse_test_response(&self, response_text: &str) -> Option<String> {
        extract_account_test_response_text(response_text)
    }
}

fn extract_model_ids_from_models_response(body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_model_ids_from_value(&value, &mut out);
    out
}

fn collect_model_ids_from_value(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_model_id_item(item, out);
            }
        }
        Value::Object(map) => {
            for key in ["data", "models", "modelList", "items"] {
                if let Some(items) = map.get(key).and_then(|value| value.as_array()) {
                    for item in items {
                        collect_model_id_item(item, out);
                    }
                }
            }
            if let Some(default_model) = map.get("defaultModel") {
                collect_model_id_item(default_model, out);
            }
        }
        _ => {}
    }
}

fn collect_model_id_item(value: &Value, out: &mut Vec<String>) {
    if let Some(model) = value.as_str() {
        out.push(model.to_string());
        return;
    }
    let Some(map) = value.as_object() else {
        return;
    };
    for key in ["id", "model", "modelId", "model_id"] {
        if let Some(model) = map.get(key).and_then(|value| value.as_str()) {
            out.push(model.to_string());
            return;
        }
    }
}

fn extract_account_test_response_text(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value
        .get("content")
        .and_then(|content| content.as_array())
        .and_then(|items| {
            items.iter().find_map(|item| {
                item.get("text")
                    .and_then(|text| text.as_str())
                    .map(|text| text.trim().to_string())
                    .filter(|text| !text.is_empty())
            })
        })
        .or_else(|| {
            value
                .get("choices")
                .and_then(|choices| choices.as_array())
                .and_then(|choices| choices.first())
                .and_then(|choice| choice.get("message"))
                .and_then(|message| message.get("content"))
                .and_then(|content| content.as_str())
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        })
}
