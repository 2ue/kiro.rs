//! Claude 路由功能与协议入口错误构造。

use axum::http::{StatusCode, header};
use bytes::Bytes;
use serde_json::{Value, json};

use crate::common::contracts::facts::RequestFacts;
use crate::common::contracts::ingress::{FeatureOutcome, IngressError, RouteFeatureId};
use crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE;
use crate::config::{
    DEFAULT_MISSING_MAX_TOKENS_VALUE, InjectionId, LocalRequestCompatConfig,
    MissingMaxTokensPolicy, PayloadGuardMode, PayloadShapingConfig, ThinkingTriggerMode,
};
use crate::platform::features::{PlatformFuture, PlatformRouteFeatures, RouteFeatureContext};

use super::super::types::MessagesRequest;
use super::body_patch::BodyPatchSet;
use super::payload_guard::PayloadGuardConfig;
use super::thinking::{apply_thinking_trigger_mode, override_thinking_from_model_name};

impl PlatformRouteFeatures for super::super::ClaudeAdapter {
    fn supported(&self) -> &'static [RouteFeatureId] {
        &[
            RouteFeatureId::MissingMaxTokens,
            RouteFeatureId::ReasoningCompat,
            RouteFeatureId::HistorySanitize,
            RouteFeatureId::ThinkingModelName,
            RouteFeatureId::ThinkingTrigger,
            RouteFeatureId::PayloadGuard,
            RouteFeatureId::PayloadShaping,
            RouteFeatureId::ImageProcessing,
            RouteFeatureId::ReturnRequestModel,
            RouteFeatureId::PromptInjection,
        ]
    }

    fn preview(
        &self,
        request: &crate::common::contracts::preview::PromptInjectionPreviewInput,
        injections: &crate::config::ResolvedInjections,
    ) -> crate::common::contracts::preview::PromptInjectionPreviewResult {
        super::preview::preview(request, injections)
    }

    fn apply<'a>(
        &'a self,
        context: RouteFeatureContext<'a>,
        body: &'a Bytes,
        facts: &'a RequestFacts,
    ) -> PlatformFuture<'a, Result<FeatureOutcome, IngressError>> {
        Box::pin(async move {
            let body = apply_route_features(context, body).await?;
            let facts =
                crate::platform::ingress::RequestIngress::probe(self, &body, &facts.endpoint_label)
                    .facts;
            Ok(FeatureOutcome { body, facts })
        })
    }
}

async fn apply_route_features(
    context: RouteFeatureContext<'_>,
    raw: &Bytes,
) -> Result<Bytes, IngressError> {
    let RouteFeatureContext {
        headers,
        features,
        injections,
        compat_profile,
        resolved_max_output_tokens,
    } = context;
    let inject = InjectionId::ALL.iter().any(|id| injections.allows(*id));
    if features.is_empty() && !inject {
        return Ok(raw.clone());
    }
    let mut patches = BodyPatchSet::default();
    let mut value: Value = serde_json::from_slice(raw)
        .map_err(|error| IngressError::invalid(error.to_string(), "invalid_json_body"))?;
    let mut previous = value.clone();
    if let Some(config) = features.missing_max_tokens
        && value.get("max_tokens").is_none()
    {
        if config.policy == MissingMaxTokensPolicy::Reject {
            return Err(IngressError::invalid(
                "max_tokens: field is required",
                "missing_max_tokens",
            ));
        }
        value["max_tokens"] = json!(config.normalized().default_value);
    }
    collect_value_patches(&previous, &value, "", &mut patches, "missing_max_tokens");
    previous = value.clone();
    if let Some(compat) = features.reasoning_compat {
        super::reasoning_compat::normalize_reasoning_value(
            &mut value,
            &compat,
            resolved_max_output_tokens,
        )
        .map_err(|error| IngressError::invalid(error, "reasoning_normalization_failed"))?;
        normalize_value_roles_and_content(&mut value, &compat);
    }
    collect_value_patches(&previous, &value, "", &mut patches, "reasoning_compat");
    previous = value.clone();
    if features.history_sanitize {
        let report = super::history_sanitize::sanitize_request_history_value(&mut value);
        if compat_profile.is_strict() && report.blocks > 0 {
            return Err(IngressError::invalid(
                PUBLIC_INVALID_REQUEST_MESSAGE,
                "strict_request_protocol_contamination",
            ));
        }
    }
    collect_value_patches(&previous, &value, "", &mut patches, "history_sanitize");
    previous = value.clone();
    for (source, model_name, trigger) in [
        (
            "thinking_model_name",
            features.thinking_model_name,
            ThinkingTriggerMode::Off,
        ),
        ("thinking_trigger", false, features.thinking_trigger),
    ] {
        if !model_name && trigger == ThinkingTriggerMode::Off {
            continue;
        }
        let mut payload = feature_payload(&value)?;
        let original_thinking = serde_json::to_value(&payload.thinking).unwrap();
        if model_name {
            override_thinking_from_model_name(&mut payload)
                .map_err(|error| IngressError::invalid(error, "invalid_thinking_model"))?;
        }
        apply_thinking_trigger_mode(&mut payload, trigger);
        if model_name {
            payload.model = payload.model.trim_end_matches("-thinking").to_string();
        }
        value["model"] = json!(payload.model);
        if let Some(thinking) = payload.thinking {
            let processed = serde_json::to_value(thinking).unwrap();
            if value.get("thinking").is_none() {
                value["thinking"] = processed;
            } else if let Some(object) = processed.as_object() {
                for (key, new) in object {
                    if original_thinking.get(key) != Some(new) {
                        value["thinking"][key] = new.clone();
                    }
                }
            }
        }
        collect_value_patches(&previous, &value, "", &mut patches, source);
        previous = value.clone();
    }
    if let Some(config) = features.image_processing {
        let mut payload = feature_payload(&value)?;
        super::image_processing::prepare_multimodal_sources(
            &mut payload,
            headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok()),
            config,
        )
        .await
        .map_err(entry_error_from_multimodal_preprocessing)?;
        // 物化（含可选压缩）之后仍超过上游 5MB 内联上限的当前轮图片，按官方 400 拒绝；
        // 不这样做模型会当作看不到图片继续回答。功能关闭时不做此检查，原样透传。
        if let Some(violation) = super::payload_guard::find_oversized_current_image(&payload) {
            return Err(IngressError::invalid(
                violation.message(),
                "current_image_too_large",
            ));
        }
        for (index, message) in payload.messages.iter().enumerate() {
            if let (Some(original), Some(processed)) = (
                value.pointer_mut(&format!("/messages/{index}/content")),
                message.content.as_array(),
            ) {
                if let Some(blocks) = original.as_array_mut() {
                    for (block, processed) in blocks.iter_mut().zip(processed) {
                        if let Some(source) = processed.get("source") {
                            block["source"] = source.clone();
                        }
                    }
                }
            }
        }
    }
    collect_value_patches(&previous, &value, "", &mut patches, "image_processing");
    previous = value.clone();
    if inject {
        let mut system = match value.get("system") {
            Some(Value::String(text)) => Some(vec![super::super::types::SystemMessage {
                text: text.clone(),
                cache_control: None,
            }]),
            Some(value) => Some(
                serde_json::from_value(value.clone())
                    .map_err(|error| IngressError::invalid(error.to_string(), "invalid_system"))?,
            ),
            None => None,
        };
        let request_model = value
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default();
        super::prompt_injection::apply_to_system(&mut system, injections, request_model);
        let mut processed = serde_json::to_value(system).unwrap();
        if let (Some(original), Some(blocks)) = (
            value.get("system").and_then(Value::as_array),
            processed.as_array_mut(),
        ) {
            for block in blocks {
                if let Some(text) = block.get("text") {
                    if let Some(existing) =
                        original.iter().find(|old| old.get("text") == Some(text))
                    {
                        *block = existing.clone();
                    }
                }
            }
        }
        value["system"] = processed;
    }
    collect_value_patches(&previous, &value, "", &mut patches, "prompt_injection");
    previous = value.clone();
    if let Some(config) = features.payload_shaping {
        let mut payload = feature_payload(&value)?;
        let before = payload.clone();
        super::payload_guard::shape_route_payload(&mut payload, config);
        for (index, (old, new)) in before.messages.iter().zip(&payload.messages).enumerate() {
            if old.content != new.content {
                value["messages"][index]["content"] = new.content.clone();
            }
        }
        if serde_json::to_value(&before.tools).unwrap()
            != serde_json::to_value(&payload.tools).unwrap()
        {
            if let (Some(original), Some(tools)) = (
                value.get_mut("tools").and_then(Value::as_array_mut),
                payload.tools,
            ) {
                for (original, tool) in original.iter_mut().zip(tools) {
                    let processed = serde_json::to_value(tool).unwrap();
                    for key in ["description", "input_schema"] {
                        if let Some(new) = processed.get(key) {
                            original[key] = new.clone();
                        }
                    }
                }
            }
        }
    }
    collect_value_patches(&previous, &value, "", &mut patches, "payload_shaping");
    previous = value.clone();
    if let Some(config) = features
        .payload_guard
        .filter(|config| config.enabled && config.mode == PayloadGuardMode::Preemptive)
    {
        let guard = route_guard_config(config, None);
        if let Some(messages) = super::payload_guard::trim_route_messages(&value, guard) {
            value["messages"] = messages;
        }
    }
    collect_value_patches(&previous, &value, "", &mut patches, "payload_guard");
    Ok(patches.apply(raw))
}

fn feature_payload(value: &Value) -> Result<MessagesRequest, IngressError> {
    let mut view = value.clone();
    if view.get("max_tokens").is_none() {
        view["max_tokens"] = json!(DEFAULT_MISSING_MAX_TOKENS_VALUE);
    }
    serde_json::from_value(view)
        .map_err(|error| IngressError::invalid(error.to_string(), "invalid_feature_payload"))
}

pub(crate) fn route_guard_config(
    config: crate::config::prompt_injection::RoutePayloadGuardConfig,
    shaping: Option<PayloadShapingConfig>,
) -> PayloadGuardConfig {
    let mut shaping_config = shaping.unwrap_or_default();
    shaping_config.enabled = shaping.is_some() && shaping_config.enabled;
    PayloadGuardConfig {
        enabled: config.enabled,
        max_bytes: config.max_bytes.saturating_sub(config.safety_margin_bytes),
        trim_history: config.trim_history,
        shaping: shaping_config,
    }
}

fn collect_value_patches(
    before: &Value,
    after: &Value,
    path: &str,
    patches: &mut BodyPatchSet,
    source: &'static str,
) {
    if before == after {
        return;
    }
    match (before, after) {
        (Value::Object(old), Value::Object(new)) => {
            for (key, value) in new {
                let pointer = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                if let Some(old) = old.get(key) {
                    collect_value_patches(old, value, &pointer, patches, source);
                } else {
                    patches.set(pointer, value.clone(), source);
                }
            }
            for key in old.keys().filter(|key| !new.contains_key(*key)) {
                patches.remove(
                    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1")),
                    source,
                );
            }
        }
        (Value::Array(old), Value::Array(new)) if old.len() == new.len() => {
            for (index, (old, new)) in old.iter().zip(new).enumerate() {
                collect_value_patches(old, new, &format!("{path}/{index}"), patches, source);
            }
        }
        _ => patches.set(path, after.clone(), source),
    }
}

fn normalize_value_roles_and_content(value: &mut Value, config: &LocalRequestCompatConfig) {
    let Some(messages) = value.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let mut system_texts = Vec::new();
    if config.normalize_message_roles {
        messages.retain(|message| {
            match message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "user" | "assistant" => true,
                "system" | "developer" => {
                    let text = message_content_text(&message["content"]);
                    if !text.trim().is_empty() {
                        system_texts.push(text);
                    }
                    false
                }
                _ => false,
            }
        });
    }
    if config.normalize_message_content {
        for message in messages {
            let content = &mut message["content"];
            *content = match content.take() {
                Value::Array(blocks) => Value::Array(
                    blocks
                        .into_iter()
                        .filter_map(|block| match block {
                            Value::Object(_) => Some(block),
                            Value::Null => None,
                            other => {
                                Some(json!({"type":"text","text":scalar_content_text(&other)}))
                            }
                        })
                        .collect(),
                ),
                Value::Null => Value::Array(Vec::new()),
                object @ Value::Object(_) => Value::Array(vec![object]),
                text @ Value::String(_) => text,
                other => Value::String(scalar_content_text(&other)),
            };
        }
    }
    if !system_texts.is_empty() {
        let mut system = match value.get("system") {
            Some(Value::Array(blocks)) => blocks.clone(),
            Some(Value::String(text)) => vec![json!({"type":"text","text":text})],
            _ => vec![],
        };
        system.extend(
            system_texts
                .into_iter()
                .map(|text| json!({"type":"text","text":text})),
        );
        value["system"] = Value::Array(system);
    }
}

/// 多模态预处理失败：远程资源下载并发已满是服务端暂时过载，按 529 overloaded_error
/// 让客户端重试（与 count_tokens 入口一致）；其余错误是请求本身的问题，按 400 拒绝。
pub(crate) fn entry_error_from_multimodal_preprocessing(message: String) -> IngressError {
    if super::image_processing::is_remote_multimodal_capacity_error(&message) {
        IngressError::overloaded(
            "Remote media processing is temporarily at capacity. Retry shortly.",
            "image_processing_capacity",
        )
    } else {
        IngressError::invalid(message, "image_processing_failed")
    }
}

impl IngressError {
    pub(crate) fn invalid(message: impl Into<String>, reason: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error_type: "invalid_request_error",
            message: message.into(),
            reason,
            original_effort: None,
        }
    }

    pub(crate) fn overloaded(message: impl Into<String>, reason: &'static str) -> Self {
        Self {
            status: StatusCode::from_u16(529).expect("529 is a valid status code"),
            error_type: "overloaded_error",
            message: message.into(),
            reason,
            original_effort: None,
        }
    }

    pub(crate) fn with_original_effort(mut self, original_effort: Option<String>) -> Self {
        self.original_effort = original_effort;
        self
    }
}

pub(crate) fn message_content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                Value::String(text) => Some(text.clone()),
                Value::Object(map) => map.get("text").and_then(Value::as_str).map(str::to_string),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => scalar_content_text(other),
    }
}

/// Text form of a non-object content value: strings verbatim, other values as compact JSON.
pub(crate) fn scalar_content_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
