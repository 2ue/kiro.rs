use super::{Platform, PlatformAdapter, claude, gemini};

static CLAUDE_ADAPTER: claude::ClaudeAdapter = claude::ClaudeAdapter;
static GEMINI_ADAPTER: gemini::GeminiAdapter = gemini::GeminiAdapter;
static ADAPTERS: [&'static dyn PlatformAdapter; 2] = [&CLAUDE_ADAPTER, &GEMINI_ADAPTER];

/// Protocol-compatibility helpers an account can opt into.
///
/// The implementations live with the adapter that owns them; this module is the
/// only door the account and dispatch layers go through, so they never name an
/// adapter module directly.
pub(crate) mod compat {
    pub(crate) use super::claude::canned::{
        json_blocks as canned_json_blocks, sse_blocks as canned_sse_blocks,
    };
    pub(crate) use super::claude::canned::{
        json_message as canned_json_message, sse_message as canned_sse_message,
    };
    pub(crate) use super::claude::content_blocks::degrade_documents;
    pub(crate) use super::claude::identity_answer::answer as identity_answer;
    pub(crate) use super::claude::identity_guard::{
        StreamScrubber as IdentityStreamScrubber, scrub_message as scrub_identity,
    };
    pub(crate) use super::claude::integer_style::{
        json_response as fingerprint_json_response, probe_count as fingerprint_probe_count,
        small_answer as fingerprint_small_answer, sse_response as fingerprint_sse_response,
    };
    pub(crate) use super::claude::knowledge_answer::{
        json_response as ladder_json_response, ladder_choice, sse_response as ladder_sse_response,
    };
    pub(crate) use super::claude::model_limits::{
        ModelMinMaxTokensRule, apply_min_max_tokens, min_max_tokens_for,
    };
    pub(crate) use super::claude::response_shape::seed_identity_prompt;
    pub(crate) use super::claude::response_shape::{
        StreamUsageState, apply_stop_sequences, close_incomplete_stream, fill_message_body,
        flatten_system_prompt, normalize_sse_framing, normalize_stream_usage_with,
        request_stop_sequences, request_wants_thinking, strip_antml_namespace,
        strip_unrequested_thinking, substitute_thinking_signatures,
    };
    pub(crate) use super::claude::server_tools::blocks_for as server_tool_blocks;
    pub(crate) use super::claude::server_tools::usage_for as server_tool_usage;
    pub(crate) use super::claude::signature::ThinkingSignatureState;
    pub(crate) use super::claude::structured_answer::answer as structured_answer;
}

pub fn registry() -> &'static [&'static dyn PlatformAdapter] {
    &ADAPTERS
}
pub fn adapter(platform: Platform) -> &'static dyn PlatformAdapter {
    registered_adapter(platform).expect("request platform must have a registered adapter")
}

pub fn registered_adapter(platform: Platform) -> Option<&'static dyn PlatformAdapter> {
    registry()
        .iter()
        .copied()
        .find(|adapter| adapter.platform() == platform)
}

pub(crate) fn downstream_protocol(
    platform: Platform,
) -> Option<&'static dyn super::ingress::DownstreamProtocol> {
    match platform {
        Platform::Gemini => Some(&super::gemini::GeminiIngress),
        Platform::Claude => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_data_platform_has_its_own_protocol_registration() {
        assert!(registered_adapter(Platform::Claude).is_some());
        assert!(registered_adapter(Platform::Gemini).is_some());
        assert_eq!(
            super::super::IngressProtocol::GeminiGenerateContent.platform(),
            Platform::Gemini
        );
    }

    #[test]
    fn registered_platforms_have_unique_ids_and_stable_adapter_identity() {
        let mut seen = std::collections::HashSet::new();
        for registered in registry() {
            assert!(seen.insert(registered.platform()));
            assert!(std::ptr::eq(*registered, adapter(registered.platform())));
        }
        let platform: Platform = serde_json::from_str("\"claude\"").unwrap();
        assert_eq!(serde_json::to_string(&platform).unwrap(), "\"claude\"");
        assert_eq!(
            super::super::IngressProtocol::AnthropicMessages.platform(),
            platform
        );
    }
}
