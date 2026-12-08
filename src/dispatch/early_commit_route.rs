//! 账号流式“提前提交首包”模式。
//!
//! 普通的首输出前重试会一直缓冲到第一个内容事件才提交下游，期间下游收不到任何字节。
//! 提前提交模式下，下游响应头和第一次尝试的 message_start 立即发出，之后每隔保活间隔发
//! ping；首个内容到达前上游出错时仍在账号内换池重放，新一次尝试的 message_start 被丢弃，
//! 下游看到的始终是同一条消息。
//!
//! 计费约束：发出去的 message_start 里 usage 全部清零。真实用量只在最后的 message_delta
//! 里给出；请求最终失败时以 SSE `error` 事件收尾，下游按“未完成”处理，不会按 message_start
//! 里的输入 token 计费。

use super::*;
use tokio::sync::mpsc;

pub type ExternalEarlyCommitDownstream =
    crate::dispatch::early_commit::ExternalEarlyCommitDownstream<AccountFinalError>;
pub(super) type EarlyCommitResponseReady =
    crate::dispatch::early_commit::EarlyCommitResponseReady<AccountFinalError>;
pub(super) use crate::dispatch::early_commit::{EarlyCommitTail, EarlyCommitTaskGuard};

#[cfg(test)]
async fn send_terminal_error(
    downstream: &ExternalEarlyCommitDownstream,
    error_id: &str,
    request_id: &str,
) {
    send_terminal_error_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        downstream,
        error_id,
        request_id,
    )
    .await;
}

pub(super) async fn send_terminal_error_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    downstream: &ExternalEarlyCommitDownstream,
    error_id: &str,
    request_id: &str,
) {
    let renderer = adapter.error_renderer();
    let error = renderer.prepare_public_error(
        crate::common::contracts::errors::PublicError {
            status: renderer.stream_public_status(),
            error_type: "api_error".to_string(),
            message: envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE.to_string(),
            headers: Vec::new(),
        },
        error_id,
        request_id,
    );
    let event = adapter
        .error_renderer()
        .render_stream_event(&error, Some(request_id));
    downstream.send_terminal_event(event).await;
}

#[cfg(test)]
fn early_commit_protocol() -> &'static dyn crate::platform::response::EarlyCommitProtocol {
    crate::platform::adapter(crate::platform::Platform::Claude).early_commit_protocol()
}

/// 提前提交模式下首个内容前的读取结果。
pub(super) enum EarlyCommitPreRead {
    /// 已遇到第一个内容事件（或终止事件），`prefix` 中是需要随后转发的字节。
    Committed(Instant),
    /// 下游已断开，不再继续读上游。
    DownstreamGone,
}

/// 提前提交模式下首个内容前的读取：message_start 交给下游通道（清零或丢弃），ping 由本函数
/// 按保活间隔补发；首个内容前的错误事件、读错误、EOF、空闲超时都返回可换池的错误。
/// 与普通模式不同，这里不设“首个内容最长等待”：只要上游还在发 ping 或数据就一直等待，
/// 避免放弃已在生成的尝试后上游仍按完整请求计费。
#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err)]
pub(super) async fn pre_read_early_commit<S>(
    downstream: &ExternalEarlyCommitDownstream,
    body_stream: &mut S,
    buffer: &mut Vec<u8>,
    prefix: &mut Vec<u8>,
    prefix_facts: &mut crate::dispatch::chunk_facts::DownstreamChunkFacts,
    lease: &AccountLease,
    route: &DispatchRequest,
    pool: &Account,
    config: &AccountsConfig,
    projection_context: Option<&ExternalUsageProjectionContext>,
    usage_capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    stream_plan: ExternalStreamProcessingPlan,
    stream_error_mask: &ExternalStreamErrorMask,
    transcript_state: &Arc<SyncMutex<Option<ExternalAnthropicTranscriptState>>>,
    stream_idle_timeout: Option<Duration>,
    outbound_model: &Option<String>,
    upstream_chunk_index: Option<&AtomicU64>,
) -> Result<EarlyCommitPreRead, ExternalForwardError>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    let mut last_chunk_at = Instant::now();
    let max_event_bytes = super::stream_runtime::max_sse_event_buffer_bytes(route.ctx.adapter);
    let mut scanner = crate::dispatch::sse::SseEventScanner::default();
    loop {
        while let Some((idx, delimiter_len)) = scanner.next_delimiter(buffer) {
            let end = idx + delimiter_len;
            let mut event =
                crate::dispatch::sse::parse(Bytes::from(buffer.drain(..end).collect::<Vec<_>>()));
            let adapter = route.ctx.adapter;
            crate::dispatch::stream::prepare_joined(&mut event, adapter);
            let semantics = crate::dispatch::stream::inspect_parsed(&event, adapter);
            if semantics.is_error {
                tracing::warn!(
                    request_id = %route.ctx.request_id,
                    error_id = %route.ctx.error_id,
                    pool_id = pool.id,
                    pool_name = %pool.name,
                    "account early-commit stream emitted error event before semantic output; failing over"
                );
                return Err(external_pre_output_stream_protocol_error(
                    SAFE_EXTERNAL_STREAM_ERROR_EVENT,
                    "stream_pre_output_error_event",
                    config,
                    outbound_model.clone(),
                ));
            }
            if crate::dispatch::early_commit::is_start_event(
                adapter.early_commit_protocol(),
                &event,
            ) {
                // 走一遍常规处理以更新用量捕获和转写状态，但发给下游的是清零版本。
                let mut processed = process_parsed_sse_event_with_plan_and_transcript(
                    event,
                    projection_context,
                    Some(usage_capture),
                    Some(stream_error_mask),
                    stream_plan,
                    transcript_state.lock().as_mut(),
                    route.client_model.as_deref(),
                );
                if !downstream
                    .forward_message_start_batch(&mut processed.events)
                    .await
                {
                    return Ok(EarlyCommitPreRead::DownstreamGone);
                }
                continue;
            }
            if adapter
                .early_commit_protocol()
                .is_keepalive_event_name(crate::dispatch::sse::event_name(&event).as_deref())
            {
                // 上游 ping 只说明连接活着；下游保活由本函数按固定间隔发送，避免重复。
                continue;
            }
            let commits_downstream = semantics.commits_pre_output;
            let mut processed = process_parsed_sse_event_with_plan_and_transcript(
                event,
                projection_context,
                Some(usage_capture),
                Some(stream_error_mask),
                stream_plan,
                transcript_state.lock().as_mut(),
                route.client_model.as_deref(),
            );
            if let Some(start) = downstream.upstream_start_usage() {
                crate::dispatch::early_commit::backfill_final_usage_batch(
                    adapter.early_commit_protocol(),
                    &mut processed,
                    &start,
                );
            }
            prefix_facts.append_complete(summarize_stream_batch_with_adapter(
                stream_plan.adapter(),
                &processed,
            ));
            prefix.extend(processed.bytes);
            if prefix.len() > max_event_bytes {
                return Err(external_pre_output_stream_protocol_error(
                    "external pre-output stream buffer exceeded limit",
                    "stream_pre_output_buffer_limit",
                    config,
                    outbound_model.clone(),
                ));
            }
            if commits_downstream {
                downstream.mark_response_committed();
                return Ok(EarlyCommitPreRead::Committed(last_chunk_at));
            }
        }

        if buffer.len() > max_event_bytes {
            return Err(external_pre_output_stream_protocol_error(
                "external pre-output stream event exceeded buffer limit",
                "stream_pre_output_buffer_limit",
                config,
                outbound_model.clone(),
            ));
        }

        tokio::select! {
            chunk = body_stream.next() => {
                if let Some(chunk) = early_commit_upstream_chunk(chunk, route, pool, config, outbound_model)? {
                    record_external_upstream_chunk(Some(&route.ctx.request_id), pool.id, upstream_chunk_index, &chunk);
                    route.latency_trace.mark_first_upstream_chunk(route.ctx.started_at());
                    last_chunk_at = Instant::now();
                    buffer.extend_from_slice(&chunk);
                }
            }
            _ = lease.wait_until_lost() => {
                return Err(account_lease_lost_forward_error(outbound_model.clone()));
            }
            _ = downstream.wait_downstream_closed() => {
                return Ok(EarlyCommitPreRead::DownstreamGone);
            }
            _ = account_stream_idle_deadline(last_chunk_at, stream_idle_timeout) => {
                return Err(early_commit_idle_error(route, pool, config, stream_idle_timeout, outbound_model));
            }
        }
    }
}

/// 读取一次上游分片：成功返回字节，读错误或提前结束都转成可换池的错误。
#[allow(clippy::result_large_err)]
fn early_commit_upstream_chunk(
    chunk: Option<Result<Bytes, reqwest::Error>>,
    route: &DispatchRequest,
    pool: &Account,
    config: &AccountsConfig,
    outbound_model: &Option<String>,
) -> Result<Option<Bytes>, ExternalForwardError> {
    match chunk {
        Some(Ok(chunk)) => Ok(Some(chunk)),
        Some(Err(err)) => {
            let message = sanitized_external_network_error("stream pre-output read failed", &err);
            tracing::warn!(
                request_id = %route.ctx.request_id,
                error_id = %route.ctx.error_id,
                pool_id = pool.id,
                pool_name = %pool.name,
                error_class = %message,
                "account early-commit stream read failed before semantic output; failing over"
            );
            Err(external_pre_output_stream_network_error(
                message,
                config,
                outbound_model.clone(),
            ))
        }
        None => {
            tracing::warn!(
                request_id = %route.ctx.request_id,
                error_id = %route.ctx.error_id,
                pool_id = pool.id,
                pool_name = %pool.name,
                "account early-commit stream ended before semantic output; failing over"
            );
            Err(external_pre_output_stream_protocol_error(
                "external upstream ended stream before semantic output",
                "stream_pre_output_eof",
                config,
                outbound_model.clone(),
            ))
        }
    }
}

fn early_commit_idle_error(
    route: &DispatchRequest,
    pool: &Account,
    config: &AccountsConfig,
    stream_idle_timeout: Option<Duration>,
    outbound_model: &Option<String>,
) -> ExternalForwardError {
    let seconds = stream_idle_timeout
        .map(|timeout| timeout.as_secs())
        .unwrap_or_default();
    tracing::warn!(
        request_id = %route.ctx.request_id,
        error_id = %route.ctx.error_id,
        pool_id = pool.id,
        pool_name = %pool.name,
        idle_timeout_secs = seconds,
        "account early-commit stream idled before semantic output; failing over"
    );
    external_pre_output_stream_network_error(
        format!(
            "model endpoint stream idle timeout before semantic output after {seconds} seconds"
        ),
        config,
        outbound_model.clone(),
    )
}

/// 下游响应：先转发通道里的 message_start / ping，后台任务交回上游流后接着转发它。
/// 响应头只带 SSE 必需的字段，上游的限流类响应头此时还不存在。
pub(super) fn early_commit_response(
    request_id: &str,
    adapter: &'static dyn crate::platform::PlatformAdapter,
    receiver: mpsc::Receiver<Bytes>,
    tail: tokio::sync::oneshot::Receiver<EarlyCommitTail>,
) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache");
    if let Some(headers) = builder.headers_mut() {
        adapter
            .error_renderer()
            .insert_request_id_headers(headers, request_id);
        headers.insert(
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        );
    }
    crate::dispatch::early_commit::early_commit_response(builder, receiver, tail)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn sse(event: &str, data: serde_json::Value) -> Vec<u8> {
        format!("event: {event}\ndata: {}\n\n", data).into_bytes()
    }

    #[tokio::test]
    async fn terminal_error_renderer_preserves_original_event_bytes() {
        let (ready_sender, _ready_receiver) = tokio::sync::oneshot::channel();
        let (downstream, mut receiver) = ExternalEarlyCommitDownstream::new(
            early_commit_protocol(),
            Arc::new(|| {}),
            ready_sender,
        );
        for (error_id, request_id) in [("err_test", "req_test"), ("错\"误\n", "请\\求\r")] {
            let message = envelope::public_message_with_error_id(
                envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                error_id,
            );
            let body = json!({
                "type": "error",
                "error": { "type": "api_error", "message": message },
                "request_id": request_id,
            });
            let expected = format!(
                "event: error\ndata: {}\n\n",
                serde_json::to_string(&body).unwrap_or_default(),
            );
            send_terminal_error(&downstream, error_id, request_id).await;
            assert_eq!(receiver.recv().await.unwrap().as_ref(), expected.as_bytes());
        }
    }

    #[tokio::test]
    async fn only_the_first_message_start_reaches_downstream() {
        let latency = Arc::new(ExternalLatencyTraceState::default());
        let (ready_sender, _ready_receiver) = tokio::sync::oneshot::channel();
        let started_at = Instant::now();
        let (downstream, mut receiver) = ExternalEarlyCommitDownstream::new(
            early_commit_protocol(),
            Arc::new(move || latency.mark_downstream_first_byte(started_at)),
            ready_sender,
        );
        let first = sse(
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_a", "usage": {"input_tokens": 10}}}),
        );
        let second = sse(
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_b", "usage": {"input_tokens": 20}}}),
        );
        assert!(downstream.forward_message_start(&first).await);
        assert!(downstream.forward_message_start(&second).await);
        let sent = receiver.recv().await.expect("first message_start");
        let text = String::from_utf8(sent.to_vec()).unwrap();
        assert!(text.contains("msg_a"));
        assert!(text.contains("\"input_tokens\":0"));
        assert!(
            receiver.try_recv().is_err(),
            "second message_start must be dropped"
        );
        // 补全 message_delta 时用最后一次尝试上游的真实值（成功的那次）。
        assert_eq!(
            downstream.upstream_start_usage().unwrap()["input_tokens"],
            20
        );
        downstream.reset_attempt_usage();
        assert!(downstream.upstream_start_usage().is_none());
    }
}
