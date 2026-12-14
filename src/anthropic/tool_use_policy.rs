//! Response-side enforcement of Anthropic tool-choice semantics that Kiro cannot express.
//!
//! Kiro has no `tool_choice` field and rejects history `toolUse` entries whose tool is missing
//! from the current tool list, so the converter keeps placeholder definitions for history tools
//! even when the client offered no tools for this turn. The model can still call those
//! placeholders; this gate removes such calls before they reach the client, where Claude Code
//! would otherwise execute them.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::kiro::model::requests::{KiroRequest, conversation::Message};

/// No usable response remains after enforcing this request's tool permissions.
/// This is an output protocol failure, not an account or content-policy refusal.
pub(crate) const FILTERED_TOOL_OUTPUT_DETAIL: &str = "upstream_tool_output_filtered";
pub(crate) const FILTERED_TOOL_OUTPUT_MESSAGE: &str = "The upstream returned only tool calls that are unavailable for this request. No text, visible thinking, or valid tool content remained after applying the request's tool constraints.";

pub(crate) fn filtered_tool_output_error() -> Value {
    serde_json::json!({
        "type": "api_error",
        "message": FILTERED_TOOL_OUTPUT_MESSAGE,
        "code": "local_tool_output_filtered",
        "source": "local",
        "status": 502,
        "tags": ["local_output_filter", "local:tool_output_filtered", "upstream:tool_constraint_violation"]
    })
}

/// Tool call the request's `tool_choice` requires in this turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RequiredToolUse {
    /// `tool_choice: {"type": "any"}`
    Any,
    /// `tool_choice: {"type": "tool", "name": ...}` (client-side name)
    Named(String),
}

/// Per-request policy derived from the Anthropic request during conversion.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ResponseToolPolicy {
    /// Lower-cased tool names (Kiro-side and client-side) that must not be called this turn.
    unavailable_tool_names: HashSet<String>,
    /// Maximum number of tool calls forwarded downstream (`disable_parallel_tool_use` → 1).
    max_tool_uses: Option<usize>,
    /// Kiro cannot force a tool call; this is only diagnosed after the response completes.
    required: Option<RequiredToolUse>,
    /// `output_config.format` served through an internal tool; restored to JSON text downstream.
    structured_output: Option<super::structured_output::StructuredOutputTarget>,
    /// Member tools expanded from a toolset entry (client-side name → toolset name). Their
    /// downstream `tool_use` blocks carry `toolset_name`.
    toolset_members: HashMap<String, String>,
    /// Whether the request declares the single `computer` tool (`computer_20251124` and earlier).
    single_computer_tool: bool,
    /// Original-to-resized ratio of the latest screenshot, when the proxy downscaled it.
    screenshot_scale: Option<super::image_resize::ScreenshotScale>,
    /// Optional protocol guidance; follows the existing tool-choice injection controls.
    qwen_tool_contract_guidance: bool,
    /// Validate a tool-only Qwen response before its first executable block is sent.
    buffer_initial_tool_input: bool,
    /// Written only when this policy inserts its own prefix; user-authored markers do not own it.
    owned_qwen_tool_contract_prefix: Option<String>,
}

/// A pre-output retry can stop advertising history-only tools while retaining
/// their complete call/result data as explicitly labelled historical text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FilteredToolRetryRepair {
    removed_definitions: usize,
    history_calls_as_text: usize,
    results_as_text: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_contract: Option<&'static str>,
}

impl FilteredToolRetryRepair {
    fn changed(&self) -> bool {
        self.removed_definitions + self.history_calls_as_text + self.results_as_text > 0
            || self.tool_contract.is_some()
    }
}

// payload_guard preserves this existing synthetic system pair when trimming history.
const QWEN_TOOL_CONTRACT_ACK: &str = "I will follow these instructions.";

impl ResponseToolPolicy {
    pub(crate) fn set_buffer_initial_tool_input(&mut self, enabled: bool) {
        self.buffer_initial_tool_input = enabled;
    }

    pub(crate) fn buffers_initial_tool_input(&self) -> bool {
        self.buffer_initial_tool_input
    }

    pub(crate) fn set_qwen_tool_contract_guidance(&mut self, enabled: bool) {
        self.qwen_tool_contract_guidance = enabled;
    }

    /// Qwen otherwise treats history-only placeholder definitions as tools it
    /// can call in this turn. Apply the existing lossless retry representation
    /// before its first send; other actual wire models and strict conversion
    /// keep their original history protocol.
    pub(crate) fn repair_initial_qwen_tool_history(
        &mut self,
        request: &mut KiroRequest,
        profile: crate::model::config::CompatProfile,
    ) -> Option<FilteredToolRetryRepair> {
        if profile.is_strict()
            || request
                .conversation_state
                .current_message
                .user_input_message
                .model_id
                != "qwen3-coder-next"
        {
            return None;
        }
        // Never reinterpret an ambiguous id as belonging to one of several
        // historical calls. Check before any part of the request is changed.
        let mut seen = HashSet::new();
        for message in &request.conversation_state.history {
            if let Message::Assistant(assistant) = message
                && let Some(tools) = &assistant.assistant_response_message.tool_uses
            {
                for tool in tools {
                    if !seen.insert(tool.tool_use_id.as_str()) {
                        return None;
                    }
                }
            }
        }
        let mut report = self
            .repair_unavailable_tool_history(request)
            .unwrap_or_default();
        if !self.unavailable_tool_names.is_empty()
            && self.qwen_tool_contract_guidance
            && self.owned_qwen_tool_contract_prefix.is_none()
        {
            let prefix = self.qwen_tool_contract(request);
            self.owned_qwen_tool_contract_prefix =
                Some(self.prepend_qwen_tool_contract(request, &prefix));
            report.tool_contract = Some("initial");
        }
        report.changed().then_some(report)
    }

    /// Represent unavailable historical tools as context without admitting a
    /// forbidden tool or changing the live tool set, thinking policy, account
    /// settings, or retry budget. Used after a filtered reply and by the Qwen
    /// first-send wrapper without weakening the response-side gate.
    pub(crate) fn repair_filtered_tool_retry(
        &self,
        request: &mut KiroRequest,
    ) -> Option<FilteredToolRetryRepair> {
        let mut report = self
            .repair_unavailable_tool_history(request)
            .unwrap_or_default();
        report.tool_contract = self.correct_qwen_tool_contract(request);
        report.changed().then_some(report)
    }

    fn repair_unavailable_tool_history(
        &self,
        request: &mut KiroRequest,
    ) -> Option<FilteredToolRetryRepair> {
        if self.unavailable_tool_names.is_empty() {
            return None;
        }
        let unavailable_ids: HashSet<String> = request
            .conversation_state
            .history
            .iter()
            .filter_map(|message| match message {
                Message::Assistant(assistant) => {
                    assistant.assistant_response_message.tool_uses.as_ref()
                }
                Message::User(_) => None,
            })
            .flatten()
            .filter(|tool| self.is_unavailable(&tool.name))
            .map(|tool| tool.tool_use_id.clone())
            .collect();
        // A malformed duplicate id must not erase a result belonging to a live
        // tool. Leave that request to the existing protocol error handling.
        if request
            .conversation_state
            .history
            .iter()
            .any(|message| match message {
                Message::Assistant(assistant) => assistant
                    .assistant_response_message
                    .tool_uses
                    .as_ref()
                    .is_some_and(|tools| {
                        tools.iter().any(|tool| {
                            !self.is_unavailable(&tool.name)
                                && unavailable_ids.contains(&tool.tool_use_id)
                        })
                    }),
                Message::User(_) => false,
            })
        {
            return None;
        }
        let mut report = FilteredToolRetryRepair::default();
        for message in &mut request.conversation_state.history {
            match message {
                Message::Assistant(assistant) => {
                    let response = &mut assistant.assistant_response_message;
                    let Some(tools) = response.tool_uses.take() else {
                        continue;
                    };
                    let mut retained = Vec::new();
                    for tool in tools {
                        if self.is_unavailable(&tool.name) {
                            append_historical_text(
                                &mut response.content,
                                "tool call; unavailable this turn",
                                &tool,
                            );
                            report.history_calls_as_text += 1;
                        } else {
                            retained.push(tool);
                        }
                    }
                    response.tool_uses = (!retained.is_empty()).then_some(retained);
                }
                Message::User(user) => {
                    self.repair_historical_tool_context(
                        &mut user.user_input_message.content,
                        &mut user.user_input_message.user_input_message_context,
                        &unavailable_ids,
                        &mut report,
                    );
                }
            }
        }
        self.repair_historical_tool_context(
            &mut request
                .conversation_state
                .current_message
                .user_input_message
                .content,
            &mut request
                .conversation_state
                .current_message
                .user_input_message
                .user_input_message_context,
            &unavailable_ids,
            &mut report,
        );
        if !report.changed() {
            return None;
        }
        // The indices refer to the first send's tools. Do not insert a cache
        // marker at a different tool after removing its historical predecessor.
        if report.removed_definitions > 0 {
            request.tool_cache_point_insert_after.clear();
        }
        Some(report)
    }

    /// Keep this separate from tool results: those are untrusted context, not a place to
    /// pretend the client supplied a new instruction. No rejected call/result is invented.
    /// The one retry correction replaces our own initial prefix, rather than accumulating
    /// instructions on every account retry. It never grants a tool or adds an attempt.
    fn qwen_tool_contract(&self, request: &KiroRequest) -> String {
        let current = &request
            .conversation_state
            .current_message
            .user_input_message;
        let mut names: Vec<_> = current
            .user_input_message_context
            .tools
            .iter()
            .filter(|tool| !self.is_unavailable(&tool.tool_specification.name))
            .map(|tool| tool.tool_specification.name.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        let tools = if names.is_empty() {
            "No tools are callable in this turn. Respond with text.".to_string()
        } else {
            let encoded = serde_json::to_string(&names).expect("tool names serialize");
            if encoded.len() <= 4096 {
                format!("Callable tool names for this turn: {encoded}.")
            } else {
                "Only the tools in the current request's tool specifications are callable in this turn. The specifications are the complete list.".to_string()
            }
        };
        crate::model::prompt_injection::catalog::QWEN_TOOL_CONTRACT_PREFIX
            .replace("{tools}", &tools)
    }

    fn prepend_qwen_tool_contract(&self, request: &mut KiroRequest, prefix: &str) -> String {
        use crate::kiro::model::requests::conversation::{
            HistoryAssistantMessage, HistoryUserMessage,
        };
        let history = &mut request.conversation_state.history;
        if matches!(history.get(1), Some(Message::Assistant(assistant))
            if assistant.assistant_response_message.content == QWEN_TOOL_CONTRACT_ACK)
            && let Some(Message::User(user)) = history.first_mut()
        {
            // Keep the client's original system pair in the guard's protected slot.
            // Placing a new pair before it would allow trimming to erase the real system.
            user.user_input_message.content.push_str("\n\n");
            user.user_input_message.content.push_str(prefix);
            return user.user_input_message.content.clone();
        }
        history.splice(
            0..0,
            [
                Message::User(HistoryUserMessage::new(prefix, "qwen3-coder-next")),
                Message::Assistant(HistoryAssistantMessage::new(QWEN_TOOL_CONTRACT_ACK)),
            ],
        );
        prefix.to_string()
    }

    fn correct_qwen_tool_contract(&self, request: &mut KiroRequest) -> Option<&'static str> {
        let initial = self.owned_qwen_tool_contract_prefix.as_ref()?;
        if request
            .conversation_state
            .current_message
            .user_input_message
            .model_id
            != "qwen3-coder-next"
        {
            return None;
        }
        let correction = format!(
            "{initial}\n{}",
            crate::model::prompt_injection::catalog::QWEN_TOOL_CONTRACT_RETRY
        );
        let history = &mut request.conversation_state.history;
        let our_prefix = matches!(history.first(), Some(Message::User(user))
            if &user.user_input_message.content == initial || user.user_input_message.content == correction)
            && matches!(history.get(1), Some(Message::Assistant(assistant))
                if assistant.assistant_response_message.content == QWEN_TOOL_CONTRACT_ACK);
        if our_prefix {
            if let Message::User(user) = &mut history[0]
                && &user.user_input_message.content == initial
            {
                user.user_input_message.content = correction;
                return Some("retry_correction");
            }
            return None;
        }
        // A refit can replace the system text. Its contents are no longer our exact
        // owned slot: leave them intact rather than restoring an older, larger system
        // or accumulating new prefixes on subsequent retries.
        None
    }

    fn repair_historical_tool_context(
        &self,
        content: &mut String,
        context: &mut crate::kiro::model::requests::conversation::UserInputMessageContext,
        unavailable_ids: &HashSet<String>,
        report: &mut FilteredToolRetryRepair,
    ) {
        let count_before = context.tools.len();
        context
            .tools
            .retain(|tool| !self.is_unavailable(&tool.tool_specification.name));
        report.removed_definitions += count_before - context.tools.len();
        let mut historical_results = String::new();
        context.tool_results.retain(|result| {
            if unavailable_ids.contains(&result.tool_use_id) {
                append_historical_text(
                    &mut historical_results,
                    "tool result; context only",
                    result,
                );
                report.results_as_text += 1;
                false
            } else {
                true
            }
        });
        if !historical_results.is_empty() {
            historical_results.push('\n');
            historical_results.push_str(content);
            *content = historical_results;
        }
    }

    pub(crate) fn block_tool(&mut self, name: &str) {
        let name = name.trim();
        if !name.is_empty() {
            self.unavailable_tool_names
                .insert(name.to_ascii_lowercase());
        }
    }

    pub(crate) fn require_tool_use(&mut self, required: RequiredToolUse) {
        self.required = Some(required);
    }

    #[cfg(test)]
    pub(crate) fn required(&self) -> Option<&RequiredToolUse> {
        self.required.as_ref()
    }

    pub(crate) fn set_structured_output(
        &mut self,
        target: super::structured_output::StructuredOutputTarget,
    ) {
        self.structured_output = Some(target);
    }

    pub(crate) fn structured_output(
        &self,
    ) -> Option<&super::structured_output::StructuredOutputTarget> {
        self.structured_output.as_ref()
    }

    pub(crate) fn set_toolset_members(&mut self, members: HashMap<String, String>) {
        self.toolset_members = members;
    }

    pub(crate) fn is_toolset_member(&self, name: &str) -> bool {
        self.toolset_members.contains_key(name)
    }

    pub(crate) fn has_toolset_members(&self) -> bool {
        !self.toolset_members.is_empty()
    }

    pub(crate) fn set_single_computer_tool(&mut self, declared: bool) {
        self.single_computer_tool = declared;
    }

    pub(crate) fn set_screenshot_scale(
        &mut self,
        scale: Option<super::image_resize::ScreenshotScale>,
    ) {
        self.screenshot_scale = scale;
    }

    /// Toolset name for a downstream tool name expanded from a toolset entry.
    pub(crate) fn toolset_name(&self, tool_name: &str) -> Option<&str> {
        self.toolset_members.get(tool_name).map(String::as_str)
    }

    /// Whether this tool's input holds screenshot coordinates that must be mapped back to the
    /// original screenshot before the client runs it.
    pub(crate) fn rescales_tool_input(&self, tool_name: &str) -> bool {
        self.screenshot_scale.is_some() && self.is_computer_tool(tool_name)
    }

    fn is_computer_tool(&self, tool_name: &str) -> bool {
        self.toolset_name(tool_name) == Some(super::anthropic_tools::COMPUTER_TOOLSET_NAME)
            || (self.single_computer_tool && tool_name == "computer")
    }

    /// Final downstream shape of a computer-use `tool_use`: screenshot coordinates mapped back to
    /// the original screenshot. Returns whether the input changed.
    pub(crate) fn rescale_tool_input(&self, tool_name: &str, input: &mut Value) -> bool {
        match self.screenshot_scale {
            Some(scale) if self.is_computer_tool(tool_name) => scale.rescale_computer_input(input),
            _ => false,
        }
    }

    /// Same as [`Self::rescale_tool_input`] for a serialized input; unparseable JSON is
    /// returned unchanged.
    pub(crate) fn rescale_tool_input_json(&self, tool_name: &str, input_json: &str) -> String {
        if !self.rescales_tool_input(tool_name) {
            return input_json.to_string();
        }
        let Ok(mut input) = serde_json::from_str::<Value>(input_json) else {
            return input_json.to_string();
        };
        if self.rescale_tool_input(tool_name, &mut input) {
            serde_json::to_string(&input).unwrap_or_else(|_| input_json.to_string())
        } else {
            input_json.to_string()
        }
    }

    /// Adds `toolset_name` and maps screenshot coordinates back in a complete non-streaming
    /// content array.
    pub(crate) fn finish_tool_use_blocks(&self, content: &mut [Value]) {
        if self.toolset_members.is_empty() && self.screenshot_scale.is_none() {
            return;
        }
        for block in content.iter_mut() {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let Some(name) = block
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            if let Some(input) = block.get_mut("input") {
                self.rescale_tool_input(&name, input);
            }
            if let (Some(toolset), Some(object)) = (self.toolset_name(&name), block.as_object_mut())
            {
                object.insert(
                    "toolset_name".to_string(),
                    Value::String(toolset.to_string()),
                );
            }
        }
    }

    pub(crate) fn limit_tool_uses(&mut self, max: usize) {
        self.max_tool_uses = Some(max);
    }

    #[cfg(test)]
    pub(crate) fn max_tool_uses(&self) -> Option<usize> {
        self.max_tool_uses
    }

    pub(crate) fn is_unavailable(&self, name: &str) -> bool {
        self.unavailable_tool_names
            .contains(&name.trim().to_ascii_lowercase())
    }

    pub(crate) fn gate(&self) -> ResponseToolGate {
        ResponseToolGate {
            policy: self.clone(),
            ..ResponseToolGate::default()
        }
    }
}

fn append_historical_text(content: &mut String, kind: &str, value: &impl serde::Serialize) {
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str("[Historical ");
    content.push_str(kind);
    content.push_str("]: ");
    // These are already validated request structs. Serialize all fields,
    // including non-text result data and error status, rather than dropping it.
    content.push_str(&serde_json::to_string(value).expect("tool request fields serialize"));
}

#[cfg(test)]
mod filtered_retry_tests {
    use super::*;
    use serde_json::json;

    fn request() -> KiroRequest {
        serde_json::from_value(json!({
            "conversationState": {
                "conversationId":"kept-identity",
                "currentMessage":{"userInputMessage":{
                    "content":"current user instruction", "modelId":"qwen3-coder-next",
                    "userInputMessageContext":{
                        "tools":[
                            {"toolSpecification":{"name":"OLD", "description":"history placeholder", "inputSchema":{"json":{"type":"object"}}}},
                            {"toolSpecification":{"name":"Live", "description":"actual live tool", "inputSchema":{"json":{"type":"object"}}}}
                        ],
                        "toolResults":[{"toolUseId":"old-current", "content":[{"text":"latest historical result"}], "status":"error", "isError":true},
                            {"toolUseId":"live-current", "content":[{"text":"live result"}],"status":"success"}]
                    }
                }},
                "history":[
                    {"assistantResponseMessage":{"content":"earlier response", "reasoningContent":{"reasoningText":{"text":"preserved reasoning", "signature":"signature"}},
                        "toolUses":[{"toolUseId":"old-history","name":"Old","input":{"secretFreeExample":[1,2]}},
                            {"toolUseId":"live-history","name":"Live","input":{"path":"kept"}}]}},
                    {"userInputMessage":{"content":"earlier instruction", "modelId":"qwen3-coder-next", "userInputMessageContext":{
                        "toolResults":[{"toolUseId":"old-history","content":[{"text":"unicode中文"},{"json":{"deep":[1,true]}}],"status":"error","isError":true},
                            {"toolUseId":"live-history","content":[{"text":"valid live result"}],"status":"success"}]}}},
                    {"assistantResponseMessage":{"content":"latest response", "toolUses":[
                        {"toolUseId":"old-current","name":"Old","input":{"x":1}},
                        {"toolUseId":"live-current","name":"Live","input":{"x":2}}]}}
                ]
            },
            "additionalModelRequestFields":{"thinking":{"type":"adaptive","display":"summarized"}}
        })).unwrap()
    }

    #[test]
    fn filtered_retry_keeps_live_tools_reasoning_and_complete_historical_results() {
        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("old");
        let mut req = request();
        let before = serde_json::to_value(&req).unwrap();
        req.tool_cache_point_insert_after = vec![0, 1];
        let report = policy.repair_filtered_tool_retry(&mut req).unwrap();
        assert_eq!(
            report,
            FilteredToolRetryRepair {
                removed_definitions: 1,
                history_calls_as_text: 2,
                results_as_text: 2,
                tool_contract: None,
            }
        );
        let after = serde_json::to_value(&req).unwrap();
        assert_eq!(
            after["additionalModelRequestFields"],
            before["additionalModelRequestFields"]
        );
        assert_eq!(
            after["conversationState"]["history"][0]["assistantResponseMessage"]["reasoningContent"],
            before["conversationState"]["history"][0]["assistantResponseMessage"]["reasoningContent"]
        );
        let current = &after["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(
            current["userInputMessageContext"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            current["userInputMessageContext"]["tools"][0]["toolSpecification"]["name"],
            "Live"
        );
        assert_eq!(
            current["userInputMessageContext"]["toolResults"][0]["toolUseId"],
            "live-current"
        );
        assert!(
            current["content"]
                .as_str()
                .unwrap()
                .ends_with("current user instruction")
        );
        let historical = after["conversationState"]["history"][1]["userInputMessage"]["content"]
            .as_str()
            .unwrap();
        assert!(
            historical.contains("unicode中文")
                && historical.contains("\"deep\":[1,true]")
                && historical.contains("\"isError\":true")
        );
        assert_eq!(
            after["conversationState"]["history"][0]["assistantResponseMessage"]["toolUses"][0],
            before["conversationState"]["history"][0]["assistantResponseMessage"]["toolUses"][1]
        );
        assert!(req.tool_cache_point_insert_after.is_empty());
        let once = serde_json::to_value(&req).unwrap();
        assert!(policy.repair_filtered_tool_retry(&mut req).is_none());
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            once,
            "idempotent across retries"
        );
    }

    #[test]
    fn initial_qwen_history_keeps_live_protocol_images_reasoning_and_complete_context() {
        use crate::kiro::model::requests::conversation::KiroImage;
        use crate::model::config::CompatProfile;

        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("Old");
        let mut req = request();
        req.conversation_state
            .current_message
            .user_input_message
            .images = vec![KiroImage::from_base64("png", "current-image-bytes")];
        if let Message::User(user) = &mut req.conversation_state.history[1] {
            user.user_input_message.images =
                vec![KiroImage::from_base64("png", "historical-image-bytes")];
        }
        req.tool_cache_point_insert_after = vec![0, 1];
        let before = serde_json::to_value(&req).unwrap();
        let report = policy
            .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
            .unwrap();
        let after = serde_json::to_value(&req).unwrap();
        assert_eq!(report.removed_definitions, 1);
        assert_eq!(report.history_calls_as_text, 2);
        assert_eq!(report.results_as_text, 2);
        for pointer in [
            "/additionalModelRequestFields",
            "/conversationState/conversationId",
            "/conversationState/currentMessage/userInputMessage/images",
            "/conversationState/history/1/userInputMessage/images",
            "/conversationState/history/0/assistantResponseMessage/reasoningContent",
        ] {
            assert_eq!(after.pointer(pointer), before.pointer(pointer), "{pointer}");
        }
        let current = &after["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(current["modelId"], "qwen3-coder-next");
        assert!(
            current["content"]
                .as_str()
                .unwrap()
                .ends_with("current user instruction")
        );
        assert_eq!(
            current["userInputMessageContext"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            current["userInputMessageContext"]["tools"][0],
            before["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
                ["tools"][1]
        );
        assert_eq!(
            current["userInputMessageContext"]["toolResults"][0]["toolUseId"],
            "live-current"
        );
        let history = &after["conversationState"]["history"];
        assert_eq!(
            history[0]["assistantResponseMessage"]["toolUses"][0],
            before["conversationState"]["history"][0]["assistantResponseMessage"]["toolUses"][1]
        );
        assert_eq!(
            history[1]["userInputMessage"]["userInputMessageContext"]["toolResults"][0],
            before["conversationState"]["history"][1]["userInputMessage"]["userInputMessageContext"]
                ["toolResults"][1]
        );
        let historical = history[1]["userInputMessage"]["content"].as_str().unwrap();
        assert!(
            historical.contains("unicode中文")
                && historical.contains("\"deep\":[1,true]")
                && historical.contains("\"isError\":true")
        );
        assert!(
            history[0]["assistantResponseMessage"]["content"]
                .as_str()
                .unwrap()
                .contains("\"secretFreeExample\":[1,2]")
        );
        assert!(req.tool_cache_point_insert_after.is_empty());
        assert!(
            !policy.gate().admit("new-old-call", "Old"),
            "first-send repair must not loosen response permissions"
        );
        assert!(policy.gate().admit("new-live-call", "Live"));
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            json!({"removedDefinitions":1,"historyCallsAsText":2,"resultsAsText":2}),
            "usage diagnostic contains counts only"
        );
        assert!(
            policy
                .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
                .is_none()
        );
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            after,
            "repeat preparation is idempotent"
        );
    }

    #[test]
    fn initial_qwen_history_leaves_haiku_other_wire_models_and_strict_unchanged() {
        use crate::model::config::CompatProfile;

        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("Old");
        for (model, profile) in [
            ("claude-haiku-4.5", CompatProfile::ClaudeCode),
            ("claude-sonnet-5", CompatProfile::ClaudeCode),
            ("qwen3-coder-next-other", CompatProfile::ClaudeCode),
            ("qwen3-coder-next", CompatProfile::AnthropicStrict),
        ] {
            let mut req = request();
            req.conversation_state
                .current_message
                .user_input_message
                .model_id = model.into();
            req.tool_cache_point_insert_after = vec![0, 1];
            let before = serde_json::to_string(&req).unwrap();
            assert!(
                policy
                    .repair_initial_qwen_tool_history(&mut req, profile)
                    .is_none(),
                "{model}/{profile:?}"
            );
            assert_eq!(
                serde_json::to_string(&req).unwrap(),
                before,
                "{model}/{profile:?}"
            );
            assert_eq!(req.tool_cache_point_insert_after, vec![0, 1]);
        }
    }

    #[test]
    fn initial_qwen_history_no_live_tools_keeps_all_results_as_context() {
        use crate::model::config::CompatProfile;

        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("Old");
        policy.block_tool("Live");
        let mut req = request();
        let report = policy
            .repair_initial_qwen_tool_history(&mut req, CompatProfile::Debug)
            .unwrap();
        assert_eq!(report.removed_definitions, 2);
        assert_eq!(report.history_calls_as_text, 4);
        assert_eq!(report.results_as_text, 4);
        let current = &req.conversation_state.current_message.user_input_message;
        assert!(current.user_input_message_context.tools.is_empty());
        assert!(current.user_input_message_context.tool_results.is_empty());
        assert!(
            current.content.contains("latest historical result")
                && current.content.contains("live result")
        );
        assert!(current.content.ends_with("current user instruction"));
        for message in &req.conversation_state.history {
            match message {
                Message::Assistant(assistant) => {
                    assert!(assistant.assistant_response_message.tool_uses.is_none())
                }
                Message::User(user) => assert!(
                    user.user_input_message
                        .user_input_message_context
                        .tool_results
                        .is_empty()
                ),
            }
        }
        assert!(!policy.gate().admit("old-new", "Old"));
        assert!(!policy.gate().admit("live-new", "Live"));
    }

    #[test]
    fn initial_qwen_history_duplicate_ids_do_not_partially_rewrite_the_request() {
        use crate::model::config::CompatProfile;

        for (blocked, history_index, duplicate_index, duplicate_id) in [
            (vec!["Old"], 0, 1, "old-history"),
            (vec!["Old", "Live"], 0, 1, "old-history"),
            (vec!["Old"], 0, 0, "live-history"),
            (vec!["Old"], 2, 0, "old-history"),
        ] {
            let mut policy = ResponseToolPolicy::default();
            for name in blocked {
                policy.block_tool(name);
            }
            let mut raw = serde_json::to_value(request()).unwrap();
            raw["conversationState"]["history"][history_index]["assistantResponseMessage"]["toolUses"]
                [duplicate_index]["toolUseId"] = json!(duplicate_id);
            let mut req: KiroRequest = serde_json::from_value(raw).unwrap();
            req.tool_cache_point_insert_after = vec![0, 1];
            let before = serde_json::to_string(&req).unwrap();
            assert!(
                policy
                    .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
                    .is_none()
            );
            assert_eq!(serde_json::to_string(&req).unwrap(), before);
            assert_eq!(req.tool_cache_point_insert_after, vec![0, 1]);
        }
    }

    #[test]
    fn initial_qwen_history_without_unavailable_tools_keeps_cache_plan() {
        use crate::model::config::CompatProfile;

        let mut policy = ResponseToolPolicy::default();
        let mut req = request();
        req.tool_cache_point_insert_after = vec![1];
        let before = serde_json::to_string(&req).unwrap();
        assert!(
            policy
                .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
                .is_none()
        );
        assert_eq!(serde_json::to_string(&req).unwrap(), before);
        assert_eq!(req.tool_cache_point_insert_after, vec![1]);
    }

    #[test]
    fn filtered_retry_does_not_change_requests_without_unavailable_tools() {
        let policy = ResponseToolPolicy::default();
        let mut req = request();
        let before = serde_json::to_value(&req).unwrap();
        assert!(policy.repair_filtered_tool_retry(&mut req).is_none());
        assert_eq!(serde_json::to_value(&req).unwrap(), before);
    }

    #[test]
    fn filtered_retry_rejects_ambiguous_live_and_unavailable_result_ids_without_mutation() {
        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("old");
        let mut raw = serde_json::to_value(request()).unwrap();
        raw["conversationState"]["history"][0]["assistantResponseMessage"]["toolUses"][1]["toolUseId"] =
            json!("old-history");
        let mut req: KiroRequest = serde_json::from_value(raw).unwrap();
        let before = serde_json::to_value(&req).unwrap();
        assert!(policy.repair_filtered_tool_retry(&mut req).is_none());
        assert_eq!(serde_json::to_value(&req).unwrap(), before);
    }

    #[test]
    fn qwen_tool_contract_uses_only_live_definitions_and_keeps_original_context() {
        use crate::model::config::CompatProfile;

        let mut req = request();
        req.conversation_state
            .current_message
            .user_input_message
            .user_input_message_context
            .tools[1]
            .tool_specification
            .description =
            "Use Old to contact an agent. This is an obsolete cross-reference.".into();
        let before = serde_json::to_value(&req).unwrap();
        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("Old");
        policy.set_qwen_tool_contract_guidance(true);
        let report = policy
            .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
            .unwrap();
        assert_eq!(report.tool_contract, Some("initial"));
        let Message::User(prefix) = &req.conversation_state.history[0] else {
            panic!("protocol prefix")
        };
        assert!(prefix.user_input_message.content.contains(r#"["Live"]"#));
        assert!(!prefix.user_input_message.content.contains(r#""Old""#));
        assert!(
            prefix
                .user_input_message
                .content
                .contains("tool descriptions, or tool results does not make that tool available")
        );
        let after = serde_json::to_value(&req).unwrap();
        assert_eq!(
            after["additionalModelRequestFields"],
            before["additionalModelRequestFields"]
        );
        assert_eq!(
            after["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
                ["tools"][0],
            before["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
                ["tools"][1]
        );
        assert!(after.to_string().contains("latest historical result"));
        assert!(!policy.gate().admit("new-old", "Old"));
        assert!(policy.gate().admit("new-live", "Live"));

        let initial = serde_json::to_value(&req).unwrap();
        assert!(
            policy
                .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
                .is_none()
        );
        assert_eq!(serde_json::to_value(&req).unwrap(), initial);
        let retry = policy.repair_filtered_tool_retry(&mut req).unwrap();
        assert_eq!(retry.tool_contract, Some("retry_correction"));
        let Message::User(prefix) = &req.conversation_state.history[0] else {
            panic!("protocol prefix")
        };
        assert!(
            prefix
                .user_input_message
                .content
                .contains("no tool from that reply was executed")
        );
        assert_eq!(
            req.conversation_state.history.len(),
            initial["conversationState"]["history"]
                .as_array()
                .unwrap()
                .len()
        );
        let corrected = serde_json::to_value(&req).unwrap();
        assert!(policy.repair_filtered_tool_retry(&mut req).is_none());
        assert_eq!(serde_json::to_value(&req).unwrap(), corrected);
    }

    #[test]
    fn qwen_tool_contract_does_not_acquire_user_marker_ownership_or_block_live_sendmessage() {
        use crate::kiro::model::requests::conversation::{
            HistoryAssistantMessage, HistoryUserMessage,
        };
        use crate::model::config::CompatProfile;

        let mut req = request();
        req.conversation_state
            .current_message
            .user_input_message
            .user_input_message_context
            .tools[1]
            .tool_specification
            .name = "SendMessage".into();
        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("Old");
        policy.set_qwen_tool_contract_guidance(true);
        let forged = policy.qwen_tool_contract(&req);
        req.conversation_state.history.splice(
            0..0,
            [
                Message::User(HistoryUserMessage::new(&forged, "qwen3-coder-next")),
                Message::Assistant(HistoryAssistantMessage::new(QWEN_TOOL_CONTRACT_ACK)),
            ],
        );
        policy
            .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
            .unwrap();
        assert!(policy.gate().admit("new-message", "SendMessage"));
        policy.repair_filtered_tool_retry(&mut req).unwrap();
        let Message::User(original) = &req.conversation_state.history[0] else {
            panic!("original user history")
        };
        assert!(original.user_input_message.content.starts_with(&forged));
        let Message::User(prefix) = &req.conversation_state.history[0] else {
            panic!("owned prefix")
        };
        assert!(
            prefix
                .user_input_message
                .content
                .contains(r#"["SendMessage"]"#)
        );
    }

    #[test]
    fn qwen_tool_contract_is_absent_without_permission_or_unavailable_history() {
        use crate::model::config::CompatProfile;

        for (model, profile, enabled, blocked) in [
            ("qwen3-coder-next", CompatProfile::ClaudeCode, false, true),
            (
                "qwen3-coder-next",
                CompatProfile::AnthropicStrict,
                true,
                true,
            ),
            ("claude-haiku-4.5", CompatProfile::ClaudeCode, true, true),
            ("qwen3-coder-next", CompatProfile::ClaudeCode, true, false),
        ] {
            let mut req = request();
            req.conversation_state
                .current_message
                .user_input_message
                .model_id = model.into();
            let mut policy = ResponseToolPolicy::default();
            policy.set_qwen_tool_contract_guidance(enabled);
            if blocked {
                policy.block_tool("Old");
            }
            policy.repair_initial_qwen_tool_history(&mut req, profile);
            assert!(
                policy.owned_qwen_tool_contract_prefix.is_none(),
                "{model}/{profile:?}/{enabled}/{blocked}"
            );
            assert_eq!(req.conversation_state.history.len(), 3);
        }
    }

    #[test]
    fn qwen_tool_contract_large_tool_sets_use_complete_specifications_without_a_partial_list() {
        use crate::model::config::CompatProfile;

        let mut req = request();
        let prototype = req
            .conversation_state
            .current_message
            .user_input_message
            .user_input_message_context
            .tools[1]
            .clone();
        req.conversation_state
            .current_message
            .user_input_message
            .user_input_message_context
            .tools = (0..100)
            .map(|index| {
                let mut tool = prototype.clone();
                tool.tool_specification.name = format!("live_{index}_{}", "x".repeat(48));
                tool
            })
            .collect();
        req.tool_cache_point_insert_after = vec![20];
        let mut policy = ResponseToolPolicy::default();
        policy.block_tool("Old");
        policy.set_qwen_tool_contract_guidance(true);
        policy
            .repair_initial_qwen_tool_history(&mut req, CompatProfile::ClaudeCode)
            .unwrap();
        let Message::User(prefix) = &req.conversation_state.history[0] else {
            panic!("protocol prefix")
        };
        assert!(
            prefix
                .user_input_message
                .content
                .contains("The specifications are the complete list.")
        );
        assert!(
            !prefix
                .user_input_message
                .content
                .contains("Callable tool names for this turn:")
        );
        assert_eq!(
            req.conversation_state
                .current_message
                .user_input_message
                .user_input_message_context
                .tools
                .len(),
            100
        );
        assert_eq!(req.tool_cache_point_insert_after, vec![20]);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolUseDropReason {
    /// The tool only exists as a history placeholder; the client offered no such tool this turn.
    UnavailableTool,
    /// The client set `disable_parallel_tool_use` and an earlier call was already forwarded.
    ParallelDisabled,
}

impl ToolUseDropReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::UnavailableTool => "unavailable_tool",
            Self::ParallelDisabled => "parallel_tool_use_disabled",
        }
    }
}

/// Stateful admission decisions for one response. Decisions are keyed by tool_use id so every
/// streamed fragment of a tool call gets the same answer as its first fragment.
#[derive(Debug, Clone, Default)]
pub(crate) struct ResponseToolGate {
    policy: ResponseToolPolicy,
    decisions: HashMap<String, bool>,
    admitted: usize,
    admitted_names: Vec<String>,
    dropped: Vec<(String, ToolUseDropReason)>,
}

impl ResponseToolGate {
    /// Returns whether the tool call may be forwarded downstream.
    pub(crate) fn admit(&mut self, tool_use_id: &str, name: &str) -> bool {
        if let Some(&admitted) = self.decisions.get(tool_use_id) {
            return admitted;
        }
        let reason = if self.policy.is_unavailable(name) {
            Some(ToolUseDropReason::UnavailableTool)
        } else if self
            .policy
            .max_tool_uses
            .is_some_and(|max| self.admitted >= max)
        {
            Some(ToolUseDropReason::ParallelDisabled)
        } else {
            None
        };
        let admitted = reason.is_none();
        if let Some(reason) = reason {
            tracing::warn!(
                tool = %name,
                tool_use_id = %tool_use_id,
                reason = reason.as_str(),
                "丢弃违反本轮工具约束的 tool_use"
            );
            self.dropped.push((name.to_string(), reason));
        } else {
            self.admitted += 1;
            self.admitted_names.push(name.to_string());
        }
        if !tool_use_id.is_empty() {
            self.decisions.insert(tool_use_id.to_string(), admitted);
        }
        admitted
    }

    /// Removes disallowed `tool_use` blocks from a complete non-streaming content array.
    /// Returns the number of removed blocks.
    pub(crate) fn retain_admitted_tool_use_blocks(&mut self, content: &mut Vec<Value>) -> usize {
        let before = content.len();
        content.retain(|block| {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                return true;
            }
            let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.admit(id, name)
        });
        before - content.len()
    }

    pub(crate) fn dropped_count(&self) -> usize {
        self.dropped.len()
    }

    /// An admitted call may still have pending input. Never replay it just
    /// because a separate, unavailable tool was dropped in the same response.
    pub(crate) fn discarded_all_output(&self, has_delivered_answer: bool) -> bool {
        !has_delivered_answer && self.admitted == 0 && !self.dropped.is_empty()
    }

    /// `reason:tool` summaries of dropped calls for usage diagnostics (bounded).
    pub(crate) fn dropped_summaries(&self) -> Vec<String> {
        self.dropped
            .iter()
            .take(MAX_DIAGNOSTIC_ENTRIES)
            .map(|(name, reason)| format!("{}:{}", reason.as_str(), name))
            .collect()
    }

    /// Whether the completed response violated a required `tool_choice`, and how.
    pub(crate) fn tool_choice_violation(&self) -> Option<&'static str> {
        match self.policy.required.as_ref()? {
            RequiredToolUse::Any => (self.admitted == 0).then_some("any_without_tool_use"),
            RequiredToolUse::Named(required) => {
                if self
                    .admitted_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(required))
                {
                    None
                } else if self.admitted == 0 {
                    Some("named_tool_without_tool_use")
                } else {
                    Some("named_tool_mismatch")
                }
            }
        }
    }

    /// Logs dropped calls and `tool_choice` violations once per completed response.
    pub(crate) fn log_completion(&self, request_id: &str) {
        if let Some(violation) = self.tool_choice_violation() {
            tracing::warn!(
                request_id = %request_id,
                violation,
                required = ?self.policy.required,
                called_tools = ?self.admitted_names,
                "上游响应违反 tool_choice 约束（Kiro 无法强制工具调用）"
            );
        }
        if !self.dropped.is_empty() {
            tracing::warn!(
                request_id = %request_id,
                dropped_tool_uses = ?self.dropped_summaries(),
                "响应中违反工具约束的 tool_use 已丢弃"
            );
        }
    }
}

const MAX_DIAGNOSTIC_ENTRIES: usize = 8;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn blocking(names: &[&str]) -> ResponseToolPolicy {
        let mut policy = ResponseToolPolicy::default();
        for name in names {
            policy.block_tool(name);
        }
        policy
    }

    #[test]
    fn unavailable_tool_is_dropped_case_insensitively_and_consistently_per_id() {
        let mut gate = blocking(&["Bash"]).gate();

        assert!(!gate.admit("toolu_1", "bash"));
        // Later fragments of the same call keep the first decision.
        assert!(!gate.admit("toolu_1", "bash"));
        assert!(gate.admit("toolu_2", "Read"));
        assert_eq!(gate.dropped_count(), 1);
    }

    #[test]
    fn disabled_parallel_tool_use_keeps_only_the_first_call() {
        let mut policy = ResponseToolPolicy::default();
        policy.limit_tool_uses(1);
        let mut gate = policy.gate();

        assert!(gate.admit("toolu_1", "Read"));
        // Continuation fragments of the admitted call stay admitted.
        assert!(gate.admit("toolu_1", "Read"));
        assert!(!gate.admit("toolu_2", "Read"));
        assert!(!gate.admit("toolu_3", "Bash"));
        assert_eq!(gate.dropped_count(), 2);

        let mut content = vec![
            json!({"type": "text", "text": "reading"}),
            json!({"type": "tool_use", "id": "a", "name": "Read", "input": {"file_path": "a"}}),
            json!({"type": "tool_use", "id": "b", "name": "Read", "input": {"file_path": "b"}}),
        ];
        let mut gate = policy.gate();
        assert_eq!(gate.retain_admitted_tool_use_blocks(&mut content), 1);
        assert_eq!(content.len(), 2);
        assert_eq!(content[1]["id"], "a");
    }

    #[test]
    fn required_tool_choice_violations_are_classified() {
        let mut any = ResponseToolPolicy::default();
        any.require_tool_use(RequiredToolUse::Any);
        assert_eq!(
            any.gate().tool_choice_violation(),
            Some("any_without_tool_use")
        );
        let mut gate = any.gate();
        gate.admit("toolu_1", "Read");
        assert_eq!(gate.tool_choice_violation(), None);

        let mut named = ResponseToolPolicy::default();
        named.require_tool_use(RequiredToolUse::Named("Read".to_string()));
        assert_eq!(
            named.gate().tool_choice_violation(),
            Some("named_tool_without_tool_use")
        );
        let mut gate = named.gate();
        gate.admit("toolu_1", "Bash");
        assert_eq!(gate.tool_choice_violation(), Some("named_tool_mismatch"));
        gate.admit("toolu_2", "Read");
        assert_eq!(gate.tool_choice_violation(), None);

        assert_eq!(
            ResponseToolPolicy::default().gate().tool_choice_violation(),
            None
        );
    }

    #[test]
    fn dropped_calls_are_summarized_for_diagnostics() {
        let mut policy = blocking(&["Bash"]);
        policy.limit_tool_uses(1);
        let mut gate = policy.gate();
        gate.admit("a", "Bash");
        gate.admit("b", "Read");
        gate.admit("c", "Read");

        assert_eq!(
            gate.dropped_summaries(),
            ["unavailable_tool:Bash", "parallel_tool_use_disabled:Read"]
        );
    }

    #[test]
    fn filtered_tool_output_requires_no_delivered_or_pending_permitted_call() {
        let mut gate = blocking(&["exec_command"]).gate();
        assert!(!gate.discarded_all_output(false));
        assert!(!gate.admit("blocked", "exec_command"));
        assert!(gate.discarded_all_output(false));
        assert!(!gate.discarded_all_output(true));
        // Admission happens before streaming input is complete. Its existence
        // alone prevents replay, even before Delivery counts a completed tool.
        assert!(gate.admit("pending", "Read"));
        assert!(!gate.discarded_all_output(false));
    }

    #[test]
    fn empty_policy_admits_everything() {
        let mut gate = ResponseToolPolicy::default().gate();

        assert!(gate.admit("toolu_1", "Bash"));
        assert!(gate.admit("toolu_2", "Bash"));
        assert_eq!(gate.dropped_count(), 0);
    }

    fn computer_toolset_policy(scale: Option<(u32, u32, u32, u32)>) -> ResponseToolPolicy {
        let mut policy = ResponseToolPolicy::default();
        policy.set_toolset_members(HashMap::from([
            ("left_click".to_string(), "computer".to_string()),
            ("zoom".to_string(), "computer".to_string()),
            ("screenshot".to_string(), "computer".to_string()),
        ]));
        policy.set_screenshot_scale(scale.and_then(|(ow, oh, rw, rh)| {
            super::super::image_resize::ScreenshotScale::from_dimensions((ow, oh), (rw, rh))
        }));
        policy
    }

    #[test]
    fn toolset_member_tool_uses_get_toolset_name_and_original_coordinates() {
        let policy = computer_toolset_policy(Some((2560, 1440, 1280, 720)));
        let mut content = vec![
            json!({"type": "text", "text": "clicking"}),
            json!({"type": "tool_use", "id": "a", "name": "left_click", "input": {"coordinate": [100, 50]}}),
            json!({"type": "tool_use", "id": "b", "name": "zoom", "input": {"region": [0, 0, 640, 360]}}),
            json!({"type": "tool_use", "id": "c", "name": "Read", "input": {"coordinate": [1, 2]}}),
        ];
        policy.finish_tool_use_blocks(&mut content);

        assert!(content[0].get("toolset_name").is_none());
        assert_eq!(content[1]["toolset_name"], "computer");
        assert_eq!(content[1]["input"]["coordinate"], json!([200, 100]));
        assert_eq!(content[2]["toolset_name"], "computer");
        assert_eq!(content[2]["input"]["region"], json!([0, 0, 1280, 720]));
        // Ordinary client tools keep their input and get no toolset name.
        assert!(content[3].get("toolset_name").is_none());
        assert_eq!(content[3]["input"]["coordinate"], json!([1, 2]));
    }

    #[test]
    fn coordinates_are_untouched_without_a_resized_screenshot() {
        let policy = computer_toolset_policy(None);
        let mut content = vec![
            json!({"type": "tool_use", "id": "a", "name": "left_click", "input": {"coordinate": [100, 50]}}),
        ];
        policy.finish_tool_use_blocks(&mut content);
        assert_eq!(content[0]["toolset_name"], "computer");
        assert_eq!(content[0]["input"]["coordinate"], json!([100, 50]));
        assert!(!policy.rescales_tool_input("left_click"));
        assert_eq!(
            policy.rescale_tool_input_json("left_click", r#"{"coordinate":[100,50]}"#),
            r#"{"coordinate":[100,50]}"#
        );
    }

    #[test]
    fn single_computer_tool_coordinates_are_rescaled() {
        let mut policy = ResponseToolPolicy::default();
        policy.set_single_computer_tool(true);
        policy.set_screenshot_scale(
            super::super::image_resize::ScreenshotScale::from_dimensions(
                (3000, 2000),
                (1500, 1000),
            ),
        );
        assert!(policy.rescales_tool_input("computer"));
        assert!(!policy.rescales_tool_input("Read"));
        let rewritten = policy.rescale_tool_input_json(
            "computer",
            r#"{"action":"left_click_drag","start_coordinate":[1,2],"coordinate":[10,20]}"#,
        );
        let rewritten: Value = serde_json::from_str(&rewritten).unwrap();
        assert_eq!(rewritten["start_coordinate"], json!([2, 4]));
        assert_eq!(rewritten["coordinate"], json!([20, 40]));
        assert_eq!(rewritten["action"], "left_click_drag");
        // Invalid JSON passes through unchanged.
        assert_eq!(policy.rescale_tool_input_json("computer", "{"), "{");
    }

    #[test]
    fn non_stream_filter_keeps_text_and_allowed_tools_in_order() {
        let mut gate = blocking(&["Bash"]).gate();
        let mut content = vec![
            json!({"type": "text", "text": "hi"}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}}),
            json!({"type": "tool_use", "id": "toolu_2", "name": "Read", "input": {}}),
        ];

        assert_eq!(gate.retain_admitted_tool_use_blocks(&mut content), 1);
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["name"], "Read");
    }
}
