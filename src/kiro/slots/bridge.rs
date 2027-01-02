//! 槽位域协议转译：Anthropic Messages 请求 → CLI prompt → Anthropic JSON / SSE。
//!
//! M0 只承接**纯文本**流量（不带 tools、不含 tool_use/tool_result/图片等非文本块）：
//! 带工具的 agent 会话仍走网关现有 HTTP 直连管线（对齐设计稿的 A3 无工具分流），
//! 避免在工具回传语义未闭环前把客户端工具循环打坏。

use std::sync::Arc;

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::anthropic::types::MessagesRequest;
use crate::kiro::slots::bus::{SlotChatRequest, SlotChatStream, SlotStreamFrame};
use crate::kiro::slots::orchestrator::{SlotLease, SlotPool};

/// 判断请求是否属于 M0 槽位域可承接的纯文本流量。
pub fn can_route_to_slot(request: &MessagesRequest) -> bool {
    if request
        .tools
        .as_ref()
        .is_some_and(|tools| !tools.is_empty())
    {
        return false;
    }
    let mut has_text = false;
    for message in &request.messages {
        match &message.content {
            Value::String(text) => {
                if !text.trim().is_empty() {
                    has_text = true;
                }
            }
            Value::Array(blocks) => {
                for block in blocks {
                    let block_type = block
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    if block_type != "text" {
                        return false;
                    }
                    if block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty())
                    {
                        has_text = true;
                    }
                }
            }
            _ => return false,
        }
    }
    has_text
}

/// 从请求 metadata 提取会话粘性键（Claude Code 的 `metadata.user_id` 内含 session id）。
pub fn session_key_from_request(request: &MessagesRequest) -> Option<String> {
    let user_id = request.metadata.as_ref()?.user_id.as_deref()?.trim();
    if user_id.is_empty() {
        return None;
    }
    if let Some(position) = user_id.find("session_") {
        return Some(user_id[position..].to_string());
    }
    Some(user_id.to_string())
}

fn content_blocks_text(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        }
        Value::Object(_) => content
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    }
}

/// 把 Anthropic messages 压平成 CLI prompt。
///
/// 单轮无 system 时直接发送用户文本（最接近真实 CLI 用法）；多轮或带 system 时按
/// 角色分段拼接完整对话，保证新会话也拿得到上下文。
pub fn build_prompt(request: &MessagesRequest) -> Result<String> {
    let system_text = request
        .system
        .as_ref()
        .map(|system| {
            system
                .iter()
                .map(|item| item.text.trim())
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        })
        .unwrap_or_default();

    let mut turns = Vec::new();
    for message in &request.messages {
        let text = content_blocks_text(&message.content).unwrap_or_default();
        let text = text.trim();
        if !text.is_empty() {
            turns.push((message.role.as_str(), text.to_string()));
        }
    }
    if turns.is_empty() {
        return Err(anyhow!("请求中没有可发送给槽位的文本内容"));
    }
    if system_text.is_empty() && turns.len() == 1 && turns[0].0 == "user" {
        return Ok(turns.remove(0).1);
    }
    let mut prompt = String::new();
    if !system_text.is_empty() {
        prompt.push_str("# System\n");
        prompt.push_str(&system_text);
        prompt.push_str("\n\n");
    }
    prompt.push_str("# Conversation\n");
    for (role, text) in turns {
        prompt.push_str(&format!("## {role}\n{text}\n\n"));
    }
    Ok(prompt.trim().to_string())
}

/// 从 Anthropic 请求提取 thinking effort（可选，仅当客户端显式给了 output_config/thinking）。
pub fn effort_from_request(_request: &MessagesRequest) -> Option<String> {
    None
}

/// 把总线事件流翻译成累积结果（非流式响应与测试共用）。
#[derive(Debug, Default)]
pub struct CliTranslator {
    pub text: String,
    pub thinking: String,
    pub cli_session: Option<String>,
    pub stop_reason: Option<String>,
    pub cli_exit_code: Option<i32>,
    pub error: Option<(String, Option<String>)>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub credits: Option<f64>,
    saw_text_delta: bool,
    saw_final_text: bool,
}

impl CliTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ingest(&mut self, frame: SlotStreamFrame) {
        match frame {
            SlotStreamFrame::Cli { raw } => self.ingest_cli_event(&raw),
            SlotStreamFrame::Text { text } => {
                if !text.is_empty() {
                    self.text.push_str(&text);
                    self.saw_text_delta = true;
                }
            }
            SlotStreamFrame::Thought { text } => {
                if !text.is_empty() {
                    self.thinking.push_str(&text);
                }
            }
            SlotStreamFrame::Session { cli_session } => {
                if !cli_session.is_empty() {
                    self.cli_session = Some(cli_session);
                }
            }
            SlotStreamFrame::Usage {
                input_tokens,
                output_tokens,
                credits,
            } => {
                if input_tokens.is_some() {
                    self.input_tokens = input_tokens;
                }
                if output_tokens.is_some() {
                    self.output_tokens = output_tokens;
                }
                if credits.is_some() {
                    self.credits = credits;
                }
            }
            SlotStreamFrame::End {
                cli_exit_code,
                cli_session,
                stop_reason,
            } => {
                self.cli_exit_code = Some(cli_exit_code);
                if let Some(session) = cli_session
                    && !session.is_empty()
                {
                    self.cli_session = Some(session);
                }
                if let Some(reason) = stop_reason
                    && !reason.is_empty()
                {
                    self.stop_reason = Some(reason);
                }
                if cli_exit_code != 0 && self.text.is_empty() && self.error.is_none() {
                    self.error = Some(("cli_died".to_string(), None));
                }
            }
            SlotStreamFrame::Error { kind, message } => {
                self.error = Some((kind, message));
            }
        }
    }

    fn ingest_cli_event(&mut self, raw: &Value) {
        let event_type = raw.get("type").and_then(Value::as_str).unwrap_or_default();
        let data = raw.get("data").cloned().unwrap_or(Value::Null);
        if let Some(session_id) = data
            .get("sessionId")
            .or_else(|| raw.get("sessionId"))
            .and_then(Value::as_str)
            .filter(|session| !session.is_empty())
        {
            self.cli_session = Some(session_id.to_string());
        }
        match event_type {
            "sessionUpdate" => {
                let update = data.get("update").unwrap_or(&Value::Null);
                let update_kind = update
                    .get("sessionUpdate")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let content = update.get("content");
                match update_kind {
                    "agent_message_chunk" => {
                        if let Some(text) = content.and_then(content_blocks_text)
                            && !text.is_empty()
                        {
                            self.text.push_str(&text);
                            self.saw_text_delta = true;
                        }
                    }
                    "agent_thought_chunk" => {
                        if let Some(text) = content.and_then(content_blocks_text)
                            && !text.is_empty()
                        {
                            self.thinking.push_str(&text);
                        }
                    }
                    _ => {}
                }
            }
            "runFinished" => {
                if let Some(status) = data.get("status").and_then(Value::as_str)
                    && !matches!(status, "success" | "ok" | "completed")
                    && self.error.is_none()
                {
                    let message = data
                        .get("error")
                        .or_else(|| data.get("message"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    self.error = Some((format!("cli_{status}"), message));
                }
                if let Some(reason) = data.get("stopReason").and_then(Value::as_str) {
                    self.stop_reason = Some(reason.to_string());
                }
                if let Some(final_text) = data.get("finalText").and_then(Value::as_str) {
                    if !self.saw_text_delta && !final_text.is_empty() {
                        self.text = final_text.to_string();
                        self.saw_final_text = true;
                    } else if final_text.is_empty() {
                        self.saw_final_text = true;
                    }
                }
                if let Some(usage) = data.get("usage") {
                    if let Some(input) = usage
                        .get("inputTokens")
                        .or_else(|| usage.get("input_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.input_tokens = Some(input);
                    }
                    if let Some(output) = usage
                        .get("outputTokens")
                        .or_else(|| usage.get("output_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.output_tokens = Some(output);
                    }
                }
            }
            "metadata" => {
                if let Some(usage) = data.get("usage") {
                    if let Some(input) = usage
                        .get("inputTokens")
                        .or_else(|| usage.get("input_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.input_tokens = Some(input);
                    }
                    if let Some(output) = usage
                        .get("outputTokens")
                        .or_else(|| usage.get("output_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.output_tokens = Some(output);
                    }
                }
            }
            "error" | "runError" => {
                let message = data
                    .get("message")
                    .or_else(|| raw.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if self.error.is_none() {
                    self.error = Some(("cli_error".to_string(), message));
                }
            }
            _ => {}
        }
    }

    /// 映射到 Anthropic stop_reason。
    pub fn anthropic_stop_reason(&self) -> String {
        if self.error.is_some() {
            return "end_turn".to_string();
        }
        match self.stop_reason.as_deref().unwrap_or("end_turn") {
            "end_turn" | "success" | "ok" | "completed" | "stop_sequence" => "end_turn".to_string(),
            "max_tokens" | "max_turn_requests" | "length" => "max_tokens".to_string(),
            "cancelled" | "cancelled_by_user" | "cancelled_by_system" => "end_turn".to_string(),
            "CONTENT_FILTERED" | "content_filtered" | "refusal" | "refused" => {
                "refusal".to_string()
            }
            other if other.to_ascii_lowercase().contains("filter") => "refusal".to_string(),
            _ => "end_turn".to_string(),
        }
    }

    #[cfg(test)]
    pub fn usage_json(&self) -> Value {
        json!({
            "input_tokens": self.input_tokens.unwrap_or(0),
            "output_tokens": self.output_tokens.unwrap_or(0),
        })
    }
}

/// Scoped to the prepared local conversation. Never attach this prompt to a
/// tool call, a summary subrequest or another forced target sharing its budget.
pub(crate) struct SlotDispatch {
    pub pool: Arc<SlotPool>,
    pub session_key: Option<String>,
    pub conversation_id: String,
    pub model: String,
    request: SlotChatRequest,
    pub served: AtomicBool,
}

impl std::fmt::Debug for SlotDispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlotDispatch")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl SlotDispatch {
    pub(crate) fn for_request(
        pool: &Arc<SlotPool>,
        payload: &MessagesRequest,
        route: &str,
        conversation_id: &str,
        model: &str,
    ) -> Option<Arc<Self>> {
        if !pool.is_enabled() || !pool.has_any_slot() || !can_route_to_slot(payload) {
            return None;
        }
        // ACP reuses a live session's model. Scope the resume key to the route
        // and serving model, and never put raw user metadata into HTTP headers.
        let session_key = session_key_from_request(payload).map(|key| {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(format!("{route}\0{model}\0{key}")))
        });
        Some(Arc::new(Self {
            pool: pool.clone(),
            session_key,
            conversation_id: conversation_id.to_owned(),
            model: model.to_owned(),
            served: AtomicBool::new(false),
            request: SlotChatRequest {
                prompt: build_prompt(payload).ok()?,
                cli_session: None,
                model: crate::model::model_identity::legacy_kiro_wire_model_id(model),
                effort: effort_from_request(payload),
                trust_all_tools: true,
                cwd_policy: "neutral".into(),
                max_turns: 1,
            },
        }))
    }

    pub(crate) async fn open(
        self: &Arc<Self>,
        id: u64,
        credential: &crate::kiro::model::credentials::KiroCredentials,
        lease: SlotLease,
        request_id: &str,
        before_send: impl FnOnce() -> Result<()>,
    ) -> Result<reqwest::Response> {
        let key = self.session_key.as_deref();
        // The daemon's own timer only starts after it has accepted the chat.
        // Bound the entire bus exchange as well, including missing HTTP headers
        // and a stream that never sends its final frame.
        let timeout = self
            .pool
            .config()
            .request_timeout_secs
            .max(1)
            .saturating_mul(1000);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout);
        let client =
            tokio::time::timeout_at(deadline, self.pool.prepare_chat(id, credential)).await??;
        let mut chat = self.request.clone();
        chat.cli_session = self.pool.cli_session_for(id, key);
        let stream = tokio::time::timeout_at(
            deadline,
            client.chat(request_id, key, &chat, timeout, before_send),
        )
        .await??;
        let mut state = SlotResponse {
            dispatch: self.clone(),
            id,
            _lease: lease,
            deadline,
            stream,
            translator: CliTranslator::new(),
            finished: false,
        };
        // Classify an explicit rejection before publishing even SSE headers.
        // A session id alone is not inference output.
        let first = state.next_chunk().await?;
        self.served.store(true, Ordering::Release);
        let body = futures::stream::unfold((Some(first), state), |(first, mut state)| async move {
            if let Some(first) = first {
                return Some((Ok::<_, std::io::Error>(first), (None, state)));
            }
            if state.finished {
                return None;
            }
            let next = state
                .next_chunk()
                .await
                .map_err(|_| std::io::Error::other("slot stream interrupted"));
            if next.is_err() {
                state.finished = true;
            }
            Some((next, (None, state)))
        });
        Ok(axum::http::Response::builder()
            .header("content-type", "application/vnd.amazon.eventstream")
            .body(reqwest::Body::wrap_stream(body))?
            .into())
    }
}

#[derive(Debug)]
pub(crate) struct ModelRejected;

pub(crate) fn is_model_rejection(message: &str) -> bool {
    message.starts_with("The model '") && message.contains("' is not available.")
}

impl std::fmt::Display for ModelRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("slot rejected the requested model")
    }
}
impl std::error::Error for ModelRejected {}

struct SlotResponse {
    dispatch: Arc<SlotDispatch>,
    id: u64,
    _lease: SlotLease,
    deadline: tokio::time::Instant,
    stream: SlotChatStream,
    translator: CliTranslator,
    finished: bool,
}

impl SlotResponse {
    // Reuse the provider's EventStream decoder so JSON and SSE share accounting,
    // cancellation, screening, deadline and external pool handling.
    async fn next_chunk(&mut self) -> Result<bytes::Bytes> {
        loop {
            let frame = tokio::time::timeout_at(self.deadline, self.stream.next_frame())
                .await??
                .ok_or_else(|| anyhow!("slot stream closed before end"))?;
            let end = matches!(frame, SlotStreamFrame::End { .. });
            self.translator.ingest(frame);
            let t = &mut self.translator;
            if let Some((kind, message)) = &t.error {
                self.finished = true;
                self.dispatch.pool.note_chat_outcome(
                    self.id,
                    self.dispatch.session_key.as_deref(),
                    None,
                    false,
                );
                if !self.dispatch.served.load(Ordering::Acquire)
                    && (kind == "model_not_supported"
                        || kind == "acp_error"
                            && message.as_deref().is_some_and(is_model_rejection))
                {
                    return Err(ModelRejected.into());
                }
                return Err(anyhow!("slot inference failed"));
            }
            let event = |name: &str, data: Value| {
                crate::kiro::parser::frame::encode_frame(
                    "event",
                    &[(":event-type", name)],
                    &serde_json::to_vec(&data).expect("valid event"),
                )
            };
            let bytes = if !t.text.is_empty() {
                event(
                    "assistantResponseEvent",
                    json!({"content":std::mem::take(&mut t.text)}),
                )
            } else if !t.thinking.is_empty() {
                event(
                    "reasoningContentEvent",
                    json!({"text":std::mem::take(&mut t.thinking)}),
                )
            } else if end {
                self.finished = true;
                self.dispatch.pool.note_chat_outcome(
                    self.id,
                    self.dispatch.session_key.as_deref(),
                    t.cli_session.take(),
                    true,
                );
                // End is authoritative even if the CLI has no usage figures.
                let mut metadata = json!({});
                if t.input_tokens.is_some() || t.output_tokens.is_some() {
                    metadata["tokenUsage"] = json!({"uncachedInputTokens":t.input_tokens.unwrap_or_default().min(i32::MAX as u64),
                        "outputTokens":t.output_tokens.unwrap_or_default().min(i32::MAX as u64)});
                }
                let stop = t.anthropic_stop_reason();
                if stop == "refusal" {
                    metadata["stopReason"] = json!("CONTENT_FILTERED");
                }
                let mut result = event("metadataEvent", metadata);
                if let Some(credits) = t.credits {
                    result.extend(event("meteringEvent", json!({"usage":credits})));
                }
                if stop == "max_tokens" {
                    result.extend(crate::kiro::parser::frame::encode_frame(
                        "exception",
                        &[(":exception-type", "ContentLengthExceededException")],
                        b"{}",
                    ));
                }
                result
            } else {
                continue;
            };
            return Ok(bytes.into());
        }
    }
}

#[cfg(test)]
impl CliTranslator {
    pub fn has_final_text(&self) -> bool {
        self.saw_final_text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::types::{Message, Metadata};

    fn plain_request(text: &str) -> MessagesRequest {
        MessagesRequest {
            model: "claude-sonnet".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: Value::String(text.to_string()),
            }],
            stream: false,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        }
    }

    #[test]
    fn plain_text_requests_route_to_slot_and_tool_requests_do_not() {
        let request = plain_request("hello");
        assert!(can_route_to_slot(&request));

        let mut with_tools = plain_request("hello");
        with_tools.tools = Some(vec![crate::anthropic::types::Tool {
            tool_type: None,
            name: "bash".to_string(),
            description: "run".to_string(),
            input_schema: Default::default(),
            max_uses: None,
            allowed_domains: None,
            blocked_domains: None,
            cache_control: None,
            configs: None,
        }]);
        assert!(!can_route_to_slot(&with_tools));

        let mut with_tool_use = plain_request("hello");
        with_tool_use.messages.push(Message {
            role: "assistant".to_string(),
            content: json!([{"type": "tool_use", "id": "t1", "name": "bash", "input": {}}]),
        });
        assert!(!can_route_to_slot(&with_tool_use));
    }

    #[test]
    fn single_user_turn_prompt_is_sent_verbatim() {
        let request = plain_request("Reply with exactly: OK");
        assert_eq!(build_prompt(&request).unwrap(), "Reply with exactly: OK");
    }

    #[test]
    fn multi_turn_prompt_includes_roles_and_system() {
        let mut request = plain_request("second");
        request.system = Some(vec![crate::anthropic::types::SystemMessage {
            text: "be terse".to_string(),
            cache_control: None,
        }]);
        request.messages.insert(
            0,
            Message {
                role: "user".to_string(),
                content: Value::String("first".to_string()),
            },
        );
        let prompt = build_prompt(&request).unwrap();
        assert!(prompt.contains("# System\nbe terse"));
        assert!(prompt.contains("## user\nfirst"));
        assert!(prompt.contains("## user\nsecond"));
    }

    #[test]
    fn session_key_prefers_session_suffix() {
        let mut request = plain_request("hi");
        request.metadata = Some(Metadata {
            user_id: Some("user_abc_account__session_0b4445e1-f5be".to_string()),
        });
        assert_eq!(
            session_key_from_request(&request).as_deref(),
            Some("session_0b4445e1-f5be")
        );
        request.metadata = None;
        assert_eq!(session_key_from_request(&request), None);
    }

    #[test]
    fn translator_parses_cli_stream_json_events() {
        let mut translator = CliTranslator::new();
        translator.ingest(SlotStreamFrame::Cli {
            raw: json!({
                "type": "sandboxStatus",
                "data": {"sessionId": "sess_123", "status": "disabled"}
            }),
        });
        translator.ingest(SlotStreamFrame::Cli {
            raw: json!({
                "type": "sessionUpdate",
                "data": {
                    "sessionId": "sess_123",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "OK-1"}
                    }
                }
            }),
        });
        translator.ingest(SlotStreamFrame::Cli {
            raw: json!({
                "type": "runFinished",
                "data": {"status": "success", "stopReason": "end_turn", "finalText": "OK-1"}
            }),
        });
        assert_eq!(translator.text, "OK-1");
        assert_eq!(translator.cli_session.as_deref(), Some("sess_123"));
        assert_eq!(translator.anthropic_stop_reason(), "end_turn");
        assert!(translator.error.is_none());
    }

    #[test]
    fn translator_falls_back_to_final_text_when_no_deltas_arrived() {
        let mut translator = CliTranslator::new();
        translator.ingest(SlotStreamFrame::Cli {
            raw: json!({
                "type": "runFinished",
                "data": {"status": "success", "finalText": "final answer", "sessionId": "sess_9"}
            }),
        });
        assert_eq!(translator.text, "final answer");
        assert!(translator.has_final_text());
    }

    #[test]
    fn translator_maps_normalized_frames_and_errors() {
        let mut translator = CliTranslator::new();
        translator.ingest(SlotStreamFrame::Session {
            cli_session: "sess_1".to_string(),
        });
        translator.ingest(SlotStreamFrame::Text {
            text: "hel".to_string(),
        });
        translator.ingest(SlotStreamFrame::Text {
            text: "lo".to_string(),
        });
        translator.ingest(SlotStreamFrame::Usage {
            input_tokens: Some(12),
            output_tokens: Some(3),
            credits: Some(0.5),
        });
        translator.ingest(SlotStreamFrame::End {
            cli_exit_code: 0,
            cli_session: Some("sess_1".to_string()),
            stop_reason: Some("end_turn".to_string()),
        });
        assert_eq!(translator.text, "hello");
        assert_eq!(translator.usage_json()["input_tokens"], 12);
        assert!(translator.error.is_none());

        let mut failed = CliTranslator::new();
        failed.ingest(SlotStreamFrame::End {
            cli_exit_code: 1,
            cli_session: None,
            stop_reason: None,
        });
        assert_eq!(
            failed.error.as_ref().map(|(kind, _)| kind.as_str()),
            Some("cli_died")
        );
    }

    #[test]
    fn stop_reason_mapping_covers_refusal_and_max_tokens() {
        let mut translator = CliTranslator::new();
        translator.stop_reason = Some("CONTENT_FILTERED".to_string());
        assert_eq!(translator.anthropic_stop_reason(), "refusal");
        translator.stop_reason = Some("max_turn_requests".to_string());
        assert_eq!(translator.anthropic_stop_reason(), "max_tokens");
        translator.stop_reason = Some("cancelled".to_string());
        assert_eq!(translator.anthropic_stop_reason(), "end_turn");
    }
}
