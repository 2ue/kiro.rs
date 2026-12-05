//! Additional Kiro event payloads.
//!
//! These events are emitted by newer Kiro runtimes but were not part of the
//! original minimal parser. Keeping them typed lets the Anthropic adapter use
//! authoritative token usage, native thinking, and upstream invalid-state
//! failures instead of treating them as opaque unknown frames.

use serde::{Deserialize, Serialize};

use crate::kiro::parser::error::ParseResult;
use crate::kiro::parser::frame::Frame;

use super::base::EventPayload;

/// Native reasoning/thinking event.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningContentEvent {
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_content: Option<String>,
}

impl EventPayload for ReasoningContentEvent {
    fn from_frame(frame: &Frame) -> ParseResult<Self> {
        frame.payload_as_event_json("reasoningContentEvent")
    }
}

/// Token usage details reported by `metadataEvent`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MetadataTokenUsage {
    #[serde(default)]
    pub uncached_input_tokens: i32,
    #[serde(default)]
    pub output_tokens: i32,
    #[serde(default)]
    pub total_tokens: i32,
    #[serde(default)]
    pub cache_read_input_tokens: i32,
    #[serde(default)]
    pub cache_write_input_tokens: i32,
}

impl MetadataTokenUsage {
    pub fn input_tokens(&self) -> i32 {
        self.uncached_input_tokens
    }

    /// Metadata can arrive in both `metadataEvent` and
    /// `messageMetadataEvent`. Some upstream versions only populate a subset
    /// of fields in the later event, so zero values must not erase an earlier
    /// positive measurement.
    pub fn merge_positive_from(&mut self, newer: &Self) {
        if newer.uncached_input_tokens > 0 {
            self.uncached_input_tokens = newer.uncached_input_tokens;
        }
        if newer.output_tokens > 0 {
            self.output_tokens = newer.output_tokens;
        }
        if newer.total_tokens > 0 {
            self.total_tokens = newer.total_tokens;
        }
        if newer.cache_read_input_tokens > 0 {
            self.cache_read_input_tokens = newer.cache_read_input_tokens;
        }
        if newer.cache_write_input_tokens > 0 {
            self.cache_write_input_tokens = newer.cache_write_input_tokens;
        }
    }
}

/// `metadataEvent.stopReason` when the upstream content filter refused the turn.
pub const CONTENT_FILTERED_STOP_REASON: &str = "CONTENT_FILTERED";

/// `metadataEvent.stopDetails.refusal`: refusal category and explanation.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MetadataRefusal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MetadataStopDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<MetadataRefusal>,
}

/// Metadata event containing authoritative token usage.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MetadataEvent {
    #[serde(default)]
    pub token_usage: Option<MetadataTokenUsage>,
    /// Upstream stop reason, e.g. `CONTENT_FILTERED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_details: Option<MetadataStopDetails>,
    /// Original trusted error envelope, when the signal arrived outside metadataEvent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_error: Option<MetadataUpstreamError>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_error_markers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataUpstreamError {
    pub event_type: String,
    pub code: String,
    pub message: String,
}

impl MetadataEvent {
    pub fn matching_error_markers(&self, markers: &[String]) -> Vec<String> {
        let refusal = self
            .stop_details
            .as_ref()
            .and_then(|details| details.refusal.as_ref());
        let mut fields = [
            self.stop_reason.as_deref(),
            refusal.and_then(|refusal| refusal.category.as_deref()),
            refusal.and_then(|refusal| refusal.explanation.as_deref()),
            self.upstream_error
                .as_ref()
                .map(|error| error.code.as_str()),
        ]
        .into_iter()
        .flatten()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
        if let Some(error) = &self.upstream_error {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&error.message) {
                for path in [
                    "/code",
                    "/message",
                    "/error/code",
                    "/error/message",
                    "/error",
                ] {
                    if let Some(field) = value.pointer(path).and_then(|v| v.as_str()) {
                        fields.push(field.to_ascii_lowercase());
                    }
                }
            } else {
                fields.push(error.message.to_ascii_lowercase());
            }
        }
        markers
            .iter()
            .filter(|marker| {
                let marker = marker.trim().to_ascii_lowercase();
                !marker.is_empty() && fields.iter().any(|field| field.contains(&marker))
            })
            .cloned()
            .collect()
    }

    /// Account and session actions are independent operator options.
    /// Match only the authoritative refusal explanation, never request text.
    pub fn selected_model_cannot_continue(&self) -> bool {
        self.stop_details
            .as_ref()
            .and_then(|d| d.refusal.as_ref())
            .and_then(|r| r.explanation.as_deref())
            .is_some_and(|e| {
                e.trim()
                    .to_ascii_lowercase()
                    .starts_with("the selected model cannot continue this conversation")
            })
    }

    pub fn cyber_refusal(&self) -> bool {
        self.stop_details
            .as_ref()
            .and_then(|d| d.refusal.as_ref())
            .and_then(|r| r.category.as_deref())
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("CYBER"))
    }

    pub fn session_block_signal(
        &self,
        content_filtered: bool,
        cyber: bool,
        access_restricted: bool,
    ) -> bool {
        // Permission failures may also carry CONTENT_FILTERED. Without a real
        // refusal category, their independent option owns the session action.
        let has_refusal_category = self
            .stop_details
            .as_ref()
            .and_then(|details| details.refusal.as_ref())
            .and_then(|refusal| refusal.category.as_deref())
            .is_some_and(|category| !category.trim().is_empty());
        if self.model_access_restricted() && !has_refusal_category {
            return access_restricted;
        }
        (cyber && self.cyber_refusal())
            || (access_restricted && self.model_access_restricted())
            || (content_filtered
                && self
                    .stop_reason
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(CONTENT_FILTERED_STOP_REASON)))
    }

    pub fn model_access_restricted(&self) -> bool {
        self.stop_details
            .as_ref()
            .and_then(|d| d.refusal.as_ref())
            .is_some_and(|r| {
                r.category.as_deref().is_none_or(|c| c.trim().is_empty())
                    && r.explanation
                        .as_deref()
                        .is_some_and(Self::access_restricted_value)
            })
            || self.upstream_error.as_ref().is_some_and(|error| {
                Self::access_restricted_value(&error.code)
                    || Self::access_restricted_error_message(&error.message)
            })
    }

    fn access_restricted_value(value: &str) -> bool {
        let value = value.trim();
        value.eq_ignore_ascii_case("model_access_restricted")
            || value.eq_ignore_ascii_case("Your access to this model is restricted.")
            || value.to_ascii_lowercase().starts_with(
                "your access to this model is restricted. you can continue using other available models.",
            )
    }

    fn access_restricted_error_message(message: &str) -> bool {
        if Self::access_restricted_value(message) {
            return true;
        }
        // Inspect only documented error fields, never arbitrary nested text or model output.
        if message.len() > 16_384 {
            return false;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(message) else {
            return false;
        };
        [
            "/code",
            "/message",
            "/error/code",
            "/error/message",
            "/error",
        ]
        .iter()
        .any(|path| {
            value
                .pointer(path)
                .and_then(|v| v.as_str())
                .is_some_and(Self::access_restricted_value)
        })
    }

    pub fn from_upstream_error(event_type: &str, code: &str, message: &str) -> Option<Self> {
        if !Self::access_restricted_value(code) && !Self::access_restricted_error_message(message) {
            return None;
        }
        Some(Self {
            upstream_error: Some(MetadataUpstreamError {
                event_type: event_type.into(),
                code: code.into(),
                message: message.into(),
            }),
            ..Default::default()
        })
    }

    pub fn account_protection_tag(
        &self,
        selected_model: bool,
        access_restricted: bool,
    ) -> Option<&'static str> {
        if selected_model && self.selected_model_cannot_continue() {
            Some("上游selected-model拒答")
        } else if access_restricted && self.model_access_restricted() {
            Some("上游模型访问受限")
        } else {
            None
        }
    }

    #[cfg(test)]
    pub fn with_token_usage(token_usage: Option<MetadataTokenUsage>) -> Self {
        Self {
            token_usage,
            ..Self::default()
        }
    }

    /// Readable refusal detail (`category: explanation`) when the upstream content filter
    /// stopped the turn. A filtered turn carries at most a little reasoning and no answer text,
    /// so without this signal it looks like an empty success and gets retried.
    pub fn content_filter_refusal(&self) -> Option<String> {
        if !self.cyber_refusal()
            && !self.selected_model_cannot_continue()
            && !self.model_access_restricted()
            && self.matched_error_markers.is_empty()
            && !self
                .stop_reason
                .as_deref()
                .is_some_and(|reason| reason.eq_ignore_ascii_case(CONTENT_FILTERED_STOP_REASON))
        {
            return None;
        }
        let refusal = self
            .stop_details
            .as_ref()
            .and_then(|details| details.refusal.as_ref());
        let category = refusal.and_then(|refusal| refusal.category.as_deref());
        let explanation = refusal.and_then(|refusal| refusal.explanation.as_deref());
        Some(match (category, explanation) {
            (Some(category), Some(explanation)) => format!("{category}: {explanation}"),
            (Some(value), None) | (None, Some(value)) => value.to_string(),
            (None, None) if self.model_access_restricted() => "model_access_restricted".into(),
            (None, None) if !self.matched_error_markers.is_empty() => self
                .upstream_error
                .as_ref()
                .map(|e| e.message.clone())
                .unwrap_or_else(|| "configured_upstream_risk_marker".into()),
            (None, None) => CONTENT_FILTERED_STOP_REASON.to_string(),
        })
    }
}

impl EventPayload for MetadataEvent {
    fn from_frame(frame: &Frame) -> ParseResult<Self> {
        frame.payload_as_event_json("metadataEvent")
    }
}

#[cfg(test)]
mod access_risk_tests {
    use super::*;

    #[test]
    fn model_restriction_requires_an_authoritative_exact_error_field() {
        for (code, message) in [
            ("model_access_restricted", ""),
            ("api_error", "model_access_restricted"),
            (
                "AccessDeniedException",
                r#"{"message":"Your access to this model is restricted."}"#,
            ),
            (
                "api_error",
                r#"{"error":{"code":"model_access_restricted"}}"#,
            ),
        ] {
            let metadata = MetadataEvent::from_upstream_error("error", code, message).unwrap();
            assert!(metadata.model_access_restricted());
            assert!(metadata.content_filter_refusal().is_some());
            assert!(metadata.session_block_signal(false, false, true));
            assert!(!metadata.session_block_signal(true, true, false));
            assert!(!metadata.cyber_refusal());
            assert!(!metadata.selected_model_cannot_continue());
            assert_eq!(metadata.upstream_error.unwrap().message, message);
        }
        for message in [
            "rate limit exceeded",
            "Access denied",
            "model_access_restricted_example",
            "Explain what model_access_restricted means.",
            r#"{"example":"model_access_restricted"}"#,
            r#"{"message":"User quoted: Your access to this model is restricted."}"#,
        ] {
            assert!(MetadataEvent::from_upstream_error("error", "api_error", message).is_none());
        }
        let output = crate::kiro::model::events::Event::AssistantResponse(
            serde_json::from_value(serde_json::json!({"content":"model_access_restricted"}))
                .unwrap(),
        );
        assert!(output.refusal_metadata().is_none());
        assert!(
            output
                .refusal_metadata_with_markers(&["model_access_restricted".into()])
                .is_none()
        );
        let error = crate::kiro::model::events::Event::Error {
            error_code: "api_error".into(),
            error_message: r#"{"message":"review REQUIRED by policy","userText":"CYBER"}"#.into(),
        };
        let markers = vec!["required by policy".into(), "CYBER".into()];
        let metadata = error.refusal_metadata_with_markers(&markers).unwrap();
        assert_eq!(metadata.matched_error_markers, vec!["required by policy"]);
        assert!(!metadata.cyber_refusal());
    }
}

/// Conversation metadata event.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MessageMetadataEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utterance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<MetadataTokenUsage>,
}

impl EventPayload for MessageMetadataEvent {
    fn from_frame(frame: &Frame) -> ParseResult<Self> {
        frame.payload_as_event_json("messageMetadataEvent")
    }
}

/// Metering event emitted by Kiro with credit usage information.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MeteringEvent {
    #[serde(default)]
    pub usage: f64,
    #[serde(default)]
    pub input_tokens: i32,
    #[serde(default)]
    pub output_tokens: i32,
}

impl EventPayload for MeteringEvent {
    fn from_frame(frame: &Frame) -> ParseResult<Self> {
        frame.payload_as_event_json("meteringEvent")
    }
}

/// Code content event emitted by Amazon Q CLI style streams.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CodeEvent {
    #[serde(default)]
    pub content: String,
}

impl EventPayload for CodeEvent {
    fn from_frame(frame: &Frame) -> ParseResult<Self> {
        frame.payload_as_event_json("codeEvent")
    }
}

/// Invalid state event returned inside an otherwise successful event stream.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InvalidStateEvent {
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub message: String,
}

impl InvalidStateEvent {
    pub fn error_text(&self) -> String {
        if self.message.is_empty() {
            self.reason.clone()
        } else {
            self.message.clone()
        }
    }
}

impl EventPayload for InvalidStateEvent {
    fn from_frame(frame: &Frame) -> ParseResult<Self> {
        frame.payload_as_event_json("invalidStateEvent")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_usage_deserializes_camel_case_and_computes_input_tokens() {
        let event: MetadataEvent = serde_json::from_str(
            r#"{
                "tokenUsage": {
                    "uncachedInputTokens": 120,
                    "cacheReadInputTokens": 30,
                    "cacheWriteInputTokens": 7,
                    "outputTokens": 11,
                    "totalTokens": 168
                }
            }"#,
        )
        .unwrap();

        let usage = event.token_usage.unwrap();
        assert_eq!(usage.input_tokens(), 120);
        assert_eq!(
            usage.uncached_input_tokens
                + usage.cache_read_input_tokens
                + usage.cache_write_input_tokens,
            157
        );
        assert_eq!(usage.output_tokens, 11);
        assert_eq!(usage.cache_write_input_tokens, 7);
    }

    #[test]
    fn high_cache_metadata_usage_keeps_large_cache_token_counts() {
        let event: MetadataEvent = serde_json::from_str(
            r#"{
                "tokenUsage": {
                    "uncachedInputTokens": 1200,
                    "cacheReadInputTokens": 180000,
                    "cacheWriteInputTokens": 24000,
                    "outputTokens": 900,
                    "totalTokens": 206100
                }
            }"#,
        )
        .unwrap();

        let usage = event.token_usage.unwrap();
        assert_eq!(usage.input_tokens(), 1200);
        assert_eq!(
            usage.uncached_input_tokens
                + usage.cache_read_input_tokens
                + usage.cache_write_input_tokens,
            205200
        );
        assert_eq!(usage.cache_read_input_tokens, 180000);
        assert_eq!(usage.cache_write_input_tokens, 24000);
        assert_eq!(usage.output_tokens, 900);
    }

    #[test]
    fn metadata_usage_merge_keeps_earlier_positive_fields() {
        let mut usage = MetadataTokenUsage {
            uncached_input_tokens: 120,
            output_tokens: 0,
            total_tokens: 157,
            cache_read_input_tokens: 30,
            cache_write_input_tokens: 7,
        };

        usage.merge_positive_from(&MetadataTokenUsage {
            uncached_input_tokens: 0,
            output_tokens: 11,
            total_tokens: 0,
            cache_read_input_tokens: 0,
            cache_write_input_tokens: 0,
        });
        usage.merge_positive_from(&MetadataTokenUsage::default());

        assert_eq!(usage.uncached_input_tokens, 120);
        assert_eq!(usage.output_tokens, 11);
        assert_eq!(usage.total_tokens, 157);
        assert_eq!(usage.cache_read_input_tokens, 30);
        assert_eq!(usage.cache_write_input_tokens, 7);
    }

    #[test]
    fn message_metadata_usage_deserializes_token_usage() {
        let event: MessageMetadataEvent = serde_json::from_str(
            r#"{
                "conversationId": "conv-1",
                "utteranceId": "utt-1",
                "tokenUsage": {
                    "uncachedInputTokens": 12,
                    "cacheReadInputTokens": 345,
                    "cacheWriteInputTokens": 67,
                    "outputTokens": 8,
                    "totalTokens": 432
                }
            }"#,
        )
        .unwrap();

        assert_eq!(event.conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(event.utterance_id.as_deref(), Some("utt-1"));
        let usage = event.token_usage.unwrap();
        assert_eq!(usage.input_tokens(), 12);
        assert_eq!(usage.cache_read_input_tokens, 345);
        assert_eq!(usage.cache_write_input_tokens, 67);
        assert_eq!(usage.output_tokens, 8);
    }

    #[test]
    fn metering_and_code_events_deserialize_without_extra_requirements() {
        let metering: MeteringEvent =
            serde_json::from_str(r#"{"usage":1.25,"inputTokens":30,"outputTokens":10}"#).unwrap();
        assert_eq!(metering.usage, 1.25);
        assert_eq!(metering.input_tokens, 30);
        assert_eq!(metering.output_tokens, 10);

        let code: CodeEvent = serde_json::from_str(r#"{"content":"println!(\"hi\");"}"#).unwrap();
        assert_eq!(code.content, "println!(\"hi\");");
    }

    #[test]
    fn invalid_state_prefers_message_but_falls_back_to_reason() {
        let with_message: InvalidStateEvent =
            serde_json::from_str(r#"{"reason":"Expired","message":"session expired"}"#).unwrap();
        assert_eq!(with_message.error_text(), "session expired");

        let without_message: InvalidStateEvent =
            serde_json::from_str(r#"{"reason":"Expired"}"#).unwrap();
        assert_eq!(without_message.error_text(), "Expired");
    }

    #[test]
    fn reasoning_content_supports_signature_and_redacted_content() {
        let event: ReasoningContentEvent =
            serde_json::from_str(r#"{"text":"thinking","signature":"sig"}"#).unwrap();
        assert_eq!(event.text, "thinking");
        assert_eq!(event.signature.as_deref(), Some("sig"));

        let redacted: ReasoningContentEvent =
            serde_json::from_str(r#"{"redactedContent":"opaque"}"#).unwrap();
        assert_eq!(redacted.redacted_content.as_deref(), Some("opaque"));
        assert!(redacted.text.is_empty());
    }
}

#[cfg(test)]
mod access_restriction_tests {
    use super::*;
    #[test]
    fn model_access_restriction_requires_the_exact_qualification_fingerprint() {
        for (category, explanation, expected) in [
            (
                None,
                "Your access to this model is restricted. You can continue using other available models. Contact support if you believe this is a mistake.",
                true,
            ),
            (None, "Your access to this model is restricted.", true),
            (
                Some("CYBER"),
                "Your access to this model is restricted.",
                false,
            ),
            (
                None,
                "The selected model cannot continue this conversation.",
                false,
            ),
            (None, "restricted content", false),
        ] {
            let event = MetadataEvent {
                stop_reason: Some("CONTENT_FILTERED".into()),
                stop_details: Some(MetadataStopDetails {
                    refusal: Some(MetadataRefusal {
                        category: category.map(str::to_owned),
                        explanation: Some(explanation.into()),
                    }),
                }),
                ..Default::default()
            };
            assert_eq!(event.model_access_restricted(), expected);
            assert_eq!(event.session_block_signal(true, true, false), !expected);
            assert_eq!(event.session_block_signal(false, false, true), expected);
        }
    }

    #[test]
    fn permission_option_does_not_override_categorized_content_refusals() {
        for category in ["CYBER", "OTHER"] {
            let mut event =
                MetadataEvent::from_upstream_error("error", "model_access_restricted", "").unwrap();
            event.stop_reason = Some("CONTENT_FILTERED".into());
            event.stop_details = Some(MetadataStopDetails {
                refusal: Some(MetadataRefusal {
                    category: Some(category.into()),
                    explanation: Some("Fixture content refusal".into()),
                }),
            });
            assert!(event.session_block_signal(true, false, false));
            assert_eq!(
                event.session_block_signal(false, true, false),
                category == "CYBER"
            );
        }
        for category in [None, Some(""), Some("  ")] {
            let event: MetadataEvent = serde_json::from_value(serde_json::json!({
                "stopReason":"CONTENT_FILTERED",
                "stopDetails":{"refusal":{
                    "category":category,
                    "explanation":"Your access to this model is restricted."
                }}
            }))
            .unwrap();
            for options in 0u8..8 {
                assert_eq!(
                    event.session_block_signal(
                        options & 1 != 0,
                        options & 2 != 0,
                        options & 4 != 0
                    ),
                    options & 4 != 0
                );
            }
        }
    }
}
