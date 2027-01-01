//! 槽位域协议转译：Anthropic Messages 请求 → CLI prompt → Anthropic JSON / SSE。
//!
//! M0 只承接**纯文本**流量（不带 tools、不含 tool_use/tool_result/图片等非文本块）：
//! 带工具的 agent 会话仍走网关现有 HTTP 直连管线（对齐设计稿的 A3 无工具分流），
//! 避免在工具回传语义未闭环前把客户端工具循环打坏。

use std::sync::Arc;

use anyhow::{Result, anyhow};
use axum::{
    body::Body,
    http::{StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use serde_json::{Value, json};

use crate::anthropic::envelope;
use crate::anthropic::inference_attempt_budget::InferenceAttemptBudget;
use crate::anthropic::types::MessagesRequest;
use crate::kiro::slots::bus::{SlotChatRequest, SlotChatStream, SlotStreamFrame};
use crate::kiro::slots::orchestrator::{SlotPool, SlotSelectionOutcome};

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

    pub fn usage_json(&self) -> Value {
        json!({
            "input_tokens": self.input_tokens.unwrap_or(0),
            "output_tokens": self.output_tokens.unwrap_or(0),
        })
    }
}

pub fn message_id() -> String {
    format!("msg_{}", uuid::Uuid::new_v4().simple())
}

/// 非流式 Anthropic message 响应体。
pub fn build_anthropic_message(model: &str, translator: &CliTranslator) -> Value {
    let mut content = Vec::new();
    if !translator.text.is_empty() {
        content.push(json!({"type": "text", "text": translator.text}));
    }
    json!({
        "id": message_id(),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": translator.anthropic_stop_reason(),
        "stop_sequence": null,
        "usage": translator.usage_json(),
    })
}

fn sse(event: &str, data: Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(&data).unwrap_or_default()
    )
}

fn message_start_sse(model: &str, id: &str) -> String {
    sse(
        "message_start",
        json!({
            "type": "message_start",
            "message": {
                "id": id,
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": model,
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0},
            }
        }),
    )
}

fn error_sse(error_type: &str, message: &str) -> String {
    sse(
        "error",
        json!({
            "type": "error",
            "error": {"type": error_type, "message": message}
        }),
    )
}

/// 槽位请求租约：保证每次成功打开的槽位对话恰好结算一次（含 SSE 客户端提前断开）。
struct SlotChatLease {
    pool: Arc<SlotPool>,
    credential_id: u64,
    session_key: Option<String>,
    settled: bool,
}

impl SlotChatLease {
    fn new(pool: &Arc<SlotPool>, credential_id: u64, session_key: Option<&str>) -> Self {
        Self {
            pool: pool.clone(),
            credential_id,
            session_key: session_key.map(str::to_string),
            settled: false,
        }
    }

    fn finish(mut self, cli_session: Option<String>, success: bool, error_kind: Option<String>) {
        self.settled = true;
        self.pool.note_chat_outcome(
            self.credential_id,
            self.session_key.as_deref(),
            cli_session,
            success,
            error_kind,
        );
    }
}

impl Drop for SlotChatLease {
    fn drop(&mut self) {
        if !self.settled {
            self.pool.note_chat_outcome(
                self.credential_id,
                self.session_key.as_deref(),
                None,
                false,
                Some("client_closed".to_string()),
            );
        }
    }
}

/// 流式响应：边读总线帧边输出 Anthropic SSE。
struct SseStreamState {
    stream: SlotChatStream,
    translator: CliTranslator,
    lease: Option<SlotChatLease>,
    text_block_open: bool,
    finished: bool,
    pending: Vec<String>,
}

impl SseStreamState {
    fn settle_lease(&mut self) {
        if let Some(lease) = self.lease.take() {
            let cli_session = self.translator.cli_session.clone();
            let error_kind = self.translator.error.as_ref().map(|(kind, _)| kind.clone());
            lease.finish(cli_session, self.translator.error.is_none(), error_kind);
        }
    }

    fn open_text_block(&mut self) -> Vec<String> {
        if self.text_block_open {
            return Vec::new();
        }
        self.text_block_open = true;
        vec![sse(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""}
            }),
        )]
    }

    fn finish_events(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        if self.text_block_open {
            self.text_block_open = false;
            events.push(sse(
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ));
        }
        if let Some((kind, message)) = &self.translator.error {
            events.push(error_sse(
                "api_error",
                &format!(
                    "slot cli failed: {kind}{}",
                    message
                        .as_deref()
                        .map(|m| format!(" ({m})"))
                        .unwrap_or_default()
                ),
            ));
            return events;
        }
        events.push(sse(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": self.translator.anthropic_stop_reason(), "stop_sequence": null},
                "usage": self.translator.usage_json(),
            }),
        ));
        events.push(sse("message_stop", json!({"type": "message_stop"})));
        events
    }
}

fn sse_response_from_stream(
    stream: SlotChatStream,
    model: String,
    lease: Option<SlotChatLease>,
) -> impl futures::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send {
    let message_id = message_id();
    let initial = vec![message_start_sse(&model, &message_id)];
    let state = SseStreamState {
        stream,
        translator: CliTranslator::new(),
        lease,
        text_block_open: false,
        finished: false,
        pending: initial,
    };
    futures::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(chunk) = state.pending.pop() {
                return Some((Ok(bytes::Bytes::from(chunk)), state));
            }
            if state.finished {
                return None;
            }
            match state.stream.next_frame().await {
                Ok(Some(frame)) => {
                    let mut events = Vec::new();
                    match &frame {
                        SlotStreamFrame::Text { text } if !text.is_empty() => {
                            events.extend(state.open_text_block());
                            events.push(sse(
                                "content_block_delta",
                                json!({
                                    "type": "content_block_delta",
                                    "index": 0,
                                    "delta": {"type": "text_delta", "text": text}
                                }),
                            ));
                        }
                        SlotStreamFrame::End { .. } | SlotStreamFrame::Error { .. } => {
                            let mut translator = std::mem::take(&mut state.translator);
                            translator.ingest(frame);
                            state.translator = translator;
                            events.extend(state.finish_events());
                            state.finished = true;
                            state.settle_lease();
                        }
                        _ => {
                            let was_error = state.translator.error.is_some();
                            state.translator.ingest(frame);
                            if !was_error && state.translator.error.is_some() {
                                events.extend(state.finish_events());
                                state.finished = true;
                                state.settle_lease();
                            }
                        }
                    }
                    if !events.is_empty() {
                        state.pending = events.into_iter().rev().collect();
                    }
                }
                Ok(None) => {
                    state.translator.ingest(SlotStreamFrame::Error {
                        kind: "stream_closed".to_string(),
                        message: Some("slot bus stream closed without end frame".to_string()),
                    });
                    state.pending = state.finish_events().into_iter().rev().collect();
                    state.finished = true;
                    state.settle_lease();
                }
                Err(error) => {
                    state.translator.ingest(SlotStreamFrame::Error {
                        kind: "bus_error".to_string(),
                        message: Some(error.to_string()),
                    });
                    state.pending = state.finish_events().into_iter().rev().collect();
                    state.finished = true;
                    state.settle_lease();
                }
            }
        }
    })
}

/// 网关入口：当 slots 启用且请求可承接时，选槽并经总线完成请求。
///
/// 返回 `None` 表示继续走现有 HTTP 直连管线（slots 关闭 / 无槽位 / 请求带工具等）。
pub async fn maybe_handle_slot_request(
    pool: &Arc<SlotPool>,
    request: &MessagesRequest,
    _endpoint: &str,
    inference_attempt_budget: &InferenceAttemptBudget,
) -> Option<Response> {
    if !pool.is_enabled() {
        return None;
    }
    if !can_route_to_slot(request) {
        return None;
    }
    let session_key = session_key_from_request(request);
    let credential_id = match pool.select_slot(session_key.as_deref()) {
        SlotSelectionOutcome::NoSlots => {
            if pool.has_any_slot() {
                inference_attempt_budget.exclude_vm_enabled_credentials();
            }
            return None;
        }
        SlotSelectionOutcome::Selected(id) => id,
        SlotSelectionOutcome::Unavailable { reason } => {
            tracing::warn!(reason = %reason, "槽位不可调度，回退本地直连");
            inference_attempt_budget.exclude_vm_enabled_credentials();
            return None;
        }
    };
    let prompt = match build_prompt(request) {
        Ok(prompt) => prompt,
        Err(error) => {
            return Some(envelope::error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                format!("slot request translation failed: {error}"),
            ));
        }
    };
    let chat_request = SlotChatRequest {
        prompt,
        cli_session: pool.cli_session_for(credential_id, session_key.as_deref()),
        model: request.model.clone(),
        effort: effort_from_request(request),
        trust_all_tools: true,
        cwd_policy: "neutral".to_string(),
        max_turns: 1,
    };
    let stream = match pool
        .open_chat(credential_id, chat_request, session_key.as_deref())
        .await
    {
        Ok(stream) => stream,
        Err(error) => {
            return Some(envelope::error_response(
                StatusCode::BAD_GATEWAY,
                "api_error",
                format!("slot request failed: {error}"),
            ));
        }
    };

    let lease = SlotChatLease::new(pool, credential_id, session_key.as_deref());
    if request.stream {
        let body = Body::from_stream(sse_response_from_stream(
            stream,
            request.model.clone(),
            Some(lease),
        ));
        let mut response = Response::new(body);
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/event-stream"),
        );
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-cache"),
        );
        response
            .headers_mut()
            .insert("x-kiro-slot", header::HeaderValue::from_static("1"));
        Some(response)
    } else {
        let mut stream = stream;
        let mut translator = CliTranslator::new();
        loop {
            match stream.next_frame().await {
                Ok(Some(frame)) => {
                    let is_terminal = matches!(
                        frame,
                        SlotStreamFrame::End { .. } | SlotStreamFrame::Error { .. }
                    );
                    translator.ingest(frame);
                    if is_terminal {
                        break;
                    }
                }
                Ok(None) => {
                    translator.ingest(SlotStreamFrame::Error {
                        kind: "stream_closed".to_string(),
                        message: Some("slot bus stream closed without end frame".to_string()),
                    });
                    break;
                }
                Err(error) => {
                    translator.ingest(SlotStreamFrame::Error {
                        kind: "bus_error".to_string(),
                        message: Some(error.to_string()),
                    });
                    break;
                }
            }
        }
        lease.finish(
            translator.cli_session.clone(),
            translator.error.is_none(),
            translator.error.as_ref().map(|(kind, _)| kind.clone()),
        );
        if let Some((kind, message)) = &translator.error {
            return Some(envelope::error_response(
                StatusCode::BAD_GATEWAY,
                "api_error",
                format!(
                    "slot cli failed: {kind}{}",
                    message
                        .as_deref()
                        .map(|m| format!(" ({m})"))
                        .unwrap_or_default()
                ),
            ));
        }
        let body = build_anthropic_message(&request.model, &translator);
        let mut response = Json(body).into_response();
        response
            .headers_mut()
            .insert("x-kiro-slot", header::HeaderValue::from_static("1"));
        Some(response)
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
    use futures::StreamExt;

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
        let message = build_anthropic_message("claude-sonnet", &translator);
        assert_eq!(message["content"][0]["text"], "OK-1");
        assert_eq!(message["stop_reason"], "end_turn");
        assert_eq!(message["role"], "assistant");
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

    #[tokio::test]
    async fn sse_stream_emits_anthropic_event_sequence() {
        use crate::kiro::slots::bus::{SlotStreamFrame, encode_chunked_frames};
        let frames = vec![
            SlotStreamFrame::Text {
                text: "hel".to_string(),
            },
            SlotStreamFrame::Text {
                text: "lo".to_string(),
            },
            SlotStreamFrame::End {
                cli_exit_code: 0,
                cli_session: None,
                stop_reason: Some("end_turn".to_string()),
            },
        ];
        let raw = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{}",
            String::from_utf8(encode_chunked_frames(&frames)).unwrap()
        );
        let stream = crate::kiro::slots::bus::test_stream_from_chunked(raw.into_bytes());
        let body_stream = sse_response_from_stream(stream, "claude-sonnet".to_string(), None);
        let chunks: Vec<_> = body_stream.collect().await;
        let mut text = String::new();
        for chunk in chunks {
            text.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert!(text.contains("event: message_start"));
        assert!(text.contains("\"type\":\"content_block_start\""));
        assert!(text.contains("\"text\":\"hel\""));
        assert!(text.contains("\"text\":\"lo\""));
        assert!(text.contains("\"type\":\"content_block_stop\""));
        assert!(text.contains("event: message_delta"));
        assert!(text.contains("\"stop_reason\":\"end_turn\""));
        assert!(text.contains("event: message_stop"));
    }
}
