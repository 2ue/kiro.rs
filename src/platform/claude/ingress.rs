//! Claude 入口声明、认证位置、探测与协议解析。

use std::sync::Arc;

use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use serde_json::{Value, json};

use super::features::apply::{message_content_text, scalar_content_text};
use super::probe::*;
use super::types::MessagesRequest;
use crate::common::contracts::facts::RequestFacts;
use crate::common::contracts::ingress::{IngressAction, IngressError, IngressProbe, IngressRoute};
use crate::config::{MissingMaxTokensConfig, MissingMaxTokensPolicy};
use crate::platform::ingress::RequestIngress;

static ROUTES: [IngressRoute; 5] = [
    IngressRoute {
        path: "/v1/models",
        action: IngressAction::ListModels,
    },
    IngressRoute {
        path: "/v1/models/{model_id}",
        action: IngressAction::GetModel,
    },
    IngressRoute {
        path: "/v1/messages",
        action: IngressAction::Generate,
    },
    IngressRoute {
        path: "/v1/messages/count_tokens",
        action: IngressAction::CountTokens,
    },
    IngressRoute {
        path: "/api/hello",
        action: IngressAction::Hello,
    },
];

impl RequestIngress for super::ClaudeAdapter {
    fn ingress_routes(&self) -> &'static [IngressRoute] {
        &ROUTES
    }

    fn extract_downstream_key(&self, headers: &HeaderMap) -> Option<String> {
        if let Some(key) = headers
            .get("x-api-key")
            .and_then(|value| value.to_str().ok())
        {
            return Some(key.to_string());
        }
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_string)
    }

    fn probe(&self, body: &Bytes, endpoint: &str) -> IngressProbe {
        let probe = Arc::new(probe_raw_messages_body(body));
        let rejection = probe.scan_error().map(entry_error_from_raw_probe);
        let complete_top_level_object = probe.complete_top_level_object;
        let max_tokens_present = probe.max_tokens_present;
        let model = probe.model.clone();
        let stream = probe.stream;
        let requested_max_tokens = probe.max_tokens.and_then(|value| i32::try_from(value).ok());
        let mut facts = super::request_cache::facts_from_parts(
            body,
            body,
            None,
            Some(probe),
            model,
            stream,
            endpoint.to_string(),
        );
        facts.max_output_tokens = requested_max_tokens;
        IngressProbe {
            facts,
            rejection,
            complete_top_level_object,
            max_tokens_present,
        }
    }

    fn prepare_dispatch(&self, facts: &RequestFacts, body: &Bytes) -> RequestFacts {
        super::request_cache::eagerly_parse_effective(facts, body, body)
    }

    fn hello(&self, request_id: &str) -> Response {
        let mut response = StatusCode::OK.into_response();
        super::errors::insert_request_id_headers(response.headers_mut(), request_id);
        response
    }
}

#[cfg(test)]
pub(crate) fn apply_missing_max_tokens_policy(
    raw_body: &mut Bytes,
    config: MissingMaxTokensConfig,
    defaulted_max_tokens: &mut Option<i32>,
) -> Result<(), IngressError> {
    let probe = probe_raw_messages_body(raw_body);
    apply_missing_max_tokens_policy_with_probe(raw_body, &probe, config, defaulted_max_tokens)
}

fn apply_missing_max_tokens_policy_with_probe(
    raw_body: &mut Bytes,
    probe: &RawMessagesBodyProbe,
    config: MissingMaxTokensConfig,
    defaulted_max_tokens: &mut Option<i32>,
) -> Result<(), IngressError> {
    if probe.max_tokens_present || !probe.complete_top_level_object {
        return Ok(());
    }

    match config.normalized().policy {
        MissingMaxTokensPolicy::Reject => Err(IngressError::invalid(
            "max_tokens: field is required",
            "missing_max_tokens",
        )),
        MissingMaxTokensPolicy::DefaultValue => {
            let default_value = config.normalized().default_value;
            match rewrite_raw_missing_top_level_max_tokens_with_probe(
                raw_body,
                probe,
                default_value,
            ) {
                Ok(Some(rewritten)) => {
                    *raw_body = rewritten;
                    *defaulted_max_tokens = Some(default_value);
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(err) => Err(IngressError::invalid(
                    format!("Invalid JSON body: {}", err),
                    "missing_max_tokens_rewrite_failed",
                )),
            }
        }
    }
}

pub(crate) fn entry_error_from_raw_probe(
    error: super::probe::RawMessagesBodyProbeError,
) -> IngressError {
    let reason = match error {
        super::probe::RawMessagesBodyProbeError::NestingTooDeep => "json_nesting_too_deep",
        super::probe::RawMessagesBodyProbeError::BodyTooLarge => "json_body_too_large",
        super::probe::RawMessagesBodyProbeError::ModelTooLong => "model_too_long",
        super::probe::RawMessagesBodyProbeError::WorkLimitExceeded => "json_probe_work_limit",
        super::probe::RawMessagesBodyProbeError::DuplicateObjectKey => "duplicate_json_object_key",
        super::probe::RawMessagesBodyProbeError::MalformedTopLevelJson => "invalid_json_body",
    };
    IngressError::invalid(error.to_string(), reason)
}

#[cfg(test)]
pub(crate) fn parse_messages_payload(
    raw_body: &Bytes,
    request_id: &str,
) -> Result<MessagesRequest, IngressError> {
    let probe = probe_raw_messages_body(raw_body);
    parse_messages_payload_with_probe(
        raw_body,
        &probe,
        request_id,
        &crate::config::LocalRequestCompatConfig::default(),
    )
}

pub(crate) fn parse_messages_payload_with_probe(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
    _request_id: &str,
    compat: &crate::config::LocalRequestCompatConfig,
) -> Result<MessagesRequest, IngressError> {
    if !probe.matches_body(raw_body) {
        return Err(IngressError::invalid(
            "raw request probe does not match the request body snapshot",
            "raw_probe_body_mismatch",
        ));
    }
    if let Some(error) = probe.scan_error() {
        return Err(entry_error_from_raw_probe(error));
    }
    let mut payload = deserialize_messages_request_with_probe(raw_body, probe)
        .map_err(|message| IngressError::invalid(message, "invalid_json_body"))?;
    if payload.model.trim().is_empty() {
        return Err(IngressError::invalid(
            "model: field is required and cannot be empty",
            "empty_model",
        ));
    }
    normalize_message_roles_and_content(&mut payload, compat)?;
    validate_typed_reasoning_protocol(&payload)?;
    Ok(payload)
}

/// Some clients put `system`/`developer` turns inside `messages`. Their text is moved into the
/// system prompt (in order), and messages with any other non-user/assistant role are dropped,
/// matching how earlier releases served these requests instead of rejecting them.
fn normalize_message_roles(payload: &mut MessagesRequest) {
    if payload
        .messages
        .iter()
        .all(|message| matches!(message.role.as_str(), "user" | "assistant"))
    {
        return;
    }
    let mut moved = 0usize;
    let mut dropped = 0usize;
    let mut kept = Vec::with_capacity(payload.messages.len());
    for message in std::mem::take(&mut payload.messages) {
        match message.role.to_ascii_lowercase().as_str() {
            "user" | "assistant" => kept.push(message),
            "system" | "developer" => {
                let text = message_content_text(&message.content);
                if !text.trim().is_empty() {
                    payload
                        .system
                        .get_or_insert_with(Vec::new)
                        .push(super::types::SystemMessage {
                            text,
                            cache_control: None,
                        });
                }
                moved += 1;
            }
            _ => dropped += 1,
        }
    }
    payload.messages = kept;
    tracing::info!(
        moved_to_system = moved,
        dropped_unknown_roles = dropped,
        "normalized non-standard message roles"
    );
}

/// Rejects roles the Anthropic API rejects, and normalizes content shapes Claude Code
/// clients may send but 上游 cannot take directly: scalar content becomes text, scalar list
/// items become text blocks, and nulls are dropped. Normalizing here keeps every later stage
/// (conversion, history, token counting) on the same string-or-block-list shape.
fn normalize_message_roles_and_content(
    payload: &mut MessagesRequest,
    compat: &crate::config::LocalRequestCompatConfig,
) -> Result<(), IngressError> {
    if compat.normalize_message_roles {
        normalize_message_roles(payload);
    }
    if !compat.normalize_message_content {
        return Ok(());
    }
    for (index, message) in payload.messages.iter_mut().enumerate() {
        let replacement = match &mut message.content {
            Value::String(_) => None,
            Value::Array(blocks) => {
                if blocks.iter().all(Value::is_object) {
                    continue;
                }
                let original_len = blocks.len();
                let normalized = std::mem::take(blocks)
                    .into_iter()
                    .filter_map(|block| match block {
                        Value::Object(_) => Some(block),
                        Value::Null => None,
                        other => Some(json!({"type": "text", "text": scalar_content_text(&other)})),
                    })
                    .collect::<Vec<_>>();
                tracing::info!(
                    message_index = index,
                    original_blocks = original_len,
                    kept_blocks = normalized.len(),
                    "消息 content 数组含非对象元素，已转为 text 块（null 已丢弃）"
                );
                *blocks = normalized;
                None
            }
            Value::Null => {
                tracing::info!(message_index = index, "消息 content 为 null，按空内容处理");
                Some(Value::Array(Vec::new()))
            }
            Value::Object(_) => {
                tracing::info!(
                    message_index = index,
                    "消息 content 为单个对象，按单元素 content 块列表处理"
                );
                Some(Value::Array(vec![message.content.take()]))
            }
            other => {
                let kind = if other.is_number() {
                    "number"
                } else {
                    "boolean"
                };
                tracing::info!(
                    message_index = index,
                    content_kind = kind,
                    "消息 content 为标量，已转为文本内容"
                );
                Some(Value::String(scalar_content_text(other)))
            }
        };
        if let Some(replacement) = replacement {
            message.content = replacement;
        }
    }
    Ok(())
}

fn validate_typed_reasoning_protocol(payload: &MessagesRequest) -> Result<(), IngressError> {
    if payload
        .output_config
        .as_ref()
        .and_then(|output_config| output_config.effort.as_deref())
        .is_some_and(|effort| super::types::parse_thinking_effort(effort).is_none())
    {
        return Err(IngressError::invalid(
            format!(
                "output_config.effort must be one of: {}",
                super::types::THINKING_EFFORT_VALUES.join(", ")
            ),
            "invalid_thinking_effort",
        ));
    }
    let Some(thinking) = payload.thinking.as_ref() else {
        return Ok(());
    };
    if !matches!(
        thinking.thinking_type.as_str(),
        "enabled" | "adaptive" | "disabled"
    ) {
        return Err(IngressError::invalid(
            "thinking.type must be one of: enabled, adaptive, disabled",
            "invalid_thinking_type",
        ));
    }
    if thinking.thinking_type == "enabled" {
        if thinking.budget_tokens < 1_024 {
            return Err(IngressError::invalid(
                "thinking.budget_tokens is required and must be at least 1024",
                "invalid_thinking_budget",
            ));
        }
        if thinking.budget_tokens >= payload.max_tokens {
            return Err(IngressError::invalid(
                "thinking.budget_tokens must be less than max_tokens",
                "invalid_thinking_budget",
            ));
        }
    }
    Ok(())
}
