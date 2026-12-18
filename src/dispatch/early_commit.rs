//! 提前提交的下游通道、任务生命周期与流合并。

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use axum::{body::Body, response::Response};
use bytes::Bytes;
use futures::StreamExt;
use parking_lot::Mutex as SyncMutex;
use tokio::sync::{mpsc, oneshot};

use crate::common::contracts::sse::{ParsedSseEvent, SseRewriteStyle};
use crate::platform::response::EarlyCommitProtocol;

use super::{sse, stream::StreamBatch};

/// 下游 SSE 通道容量：只承载 message_start、ping 和终止错误这类小事件。
const EARLY_COMMIT_CHANNEL_CAPACITY: usize = 16;

/// 提前提交模式下已打开的下游 SSE 通道。
pub struct ExternalEarlyCommitDownstream<E> {
    sender: mpsc::Sender<Bytes>,
    ready_sender: SyncMutex<Option<oneshot::Sender<EarlyCommitResponseReady<E>>>>,
    /// 已向下游发出 message_start；之后的尝试只能丢弃自己的 message_start。
    message_start_sent: AtomicBool,
    response_committed: AtomicBool,
    /// 上游真实 message_start 中的 usage（未清零），用于补全 message_delta 缺失的输入侧字段。
    upstream_start_usage: SyncMutex<Option<serde_json::Value>>,
    protocol: &'static dyn EarlyCommitProtocol,
    on_sent: Arc<dyn Fn() + Send + Sync>,
}

impl<E> std::fmt::Debug for ExternalEarlyCommitDownstream<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalEarlyCommitDownstream")
            .field(
                "start_sent",
                &self.message_start_sent.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl<E> ExternalEarlyCommitDownstream<E> {
    pub(crate) fn new(
        protocol: &'static dyn EarlyCommitProtocol,
        on_sent: Arc<dyn Fn() + Send + Sync>,
        ready_sender: oneshot::Sender<EarlyCommitResponseReady<E>>,
    ) -> (Arc<Self>, mpsc::Receiver<Bytes>) {
        let (sender, receiver) = mpsc::channel(EARLY_COMMIT_CHANNEL_CAPACITY);
        (
            Arc::new(Self {
                sender,
                ready_sender: SyncMutex::new(Some(ready_sender)),
                message_start_sent: AtomicBool::new(false),
                response_committed: AtomicBool::new(false),
                upstream_start_usage: SyncMutex::new(None),
                protocol,
                on_sent,
            }),
            receiver,
        )
    }

    pub(crate) fn message_start_sent(&self) -> bool {
        self.message_start_sent.load(Ordering::Acquire)
    }

    pub(crate) fn response_committed(&self) -> bool {
        self.response_committed.load(Ordering::Acquire)
    }

    pub(crate) fn mark_response_committed(&self) {
        self.response_committed.store(true, Ordering::Release);
        if let Some(sender) = self.ready_sender.lock().take() {
            let _ = sender.send(EarlyCommitResponseReady::Committed);
        }
    }

    pub(crate) fn fail_before_response_commit(&self, error: E) -> bool {
        self.ready_sender
            .lock()
            .take()
            .is_some_and(|sender| sender.send(EarlyCommitResponseReady::Failed(error)).is_ok())
    }

    /// 清除上一轮上游尝试的 usage，避免最终尝试缺少 message_start usage 时误用旧值。
    pub(crate) fn reset_attempt_usage(&self) {
        *self.upstream_start_usage.lock() = None;
    }

    /// 发送一段字节给下游；下游已断开时返回 false。
    pub(crate) async fn send(&self, bytes: Bytes) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let sent = self.sender.send(bytes).await.is_ok();
        if sent {
            (self.on_sent)();
        }
        sent
    }

    pub(crate) async fn send_ping(&self) -> bool {
        self.send(Bytes::from_static(self.protocol.keepalive_event()))
            .await
    }

    /// 下游客户端已断开（接收端被丢弃）。
    pub(crate) fn downstream_closed(&self) -> bool {
        self.sender.is_closed()
    }

    pub(crate) async fn wait_downstream_closed(&self) {
        self.sender.closed().await;
    }

    /// 处理一次尝试的 message_start：第一次发给下游（usage 清零），之后的直接丢弃。
    /// 返回值表示下游是否仍在线。
    #[cfg(test)]
    pub(crate) async fn forward_message_start(&self, event: &[u8]) -> bool {
        if let Some(usage) = self.protocol.start_usage(event) {
            // 每次尝试都覆盖：message_delta 只来自最终成功的那次尝试，应按它的 message_start 补全。
            *self.upstream_start_usage.lock() = Some(usage);
        }
        if self
            .message_start_sent
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return !self.downstream_closed();
        }
        let sent = self
            .send(Bytes::from(self.protocol.zero_start_usage(event)))
            .await;
        if sent {
            self.mark_response_committed();
        }
        sent
    }

    pub(crate) async fn send_terminal_event(&self, event: Bytes) {
        let _ = self.send(event).await;
    }

    pub(crate) fn upstream_start_usage(&self) -> Option<serde_json::Value> {
        self.upstream_start_usage.lock().clone()
    }
}

pub(crate) fn is_start_batch(
    protocol: &dyn EarlyCommitProtocol,
    events: &[ParsedSseEvent],
) -> bool {
    if !events.iter().all(|event| event.valid_utf8) {
        return false;
    }
    protocol.is_start_value(
        events.iter().find_map(ParsedSseEvent::event_name),
        first_data_value(events),
    )
}

fn first_data_value(events: &[ParsedSseEvent]) -> Option<&serde_json::Value> {
    events
        .iter()
        .flat_map(ParsedSseEvent::data_values)
        .next()
        .map(|(_, value)| value)
}

fn render_batch(events: &mut [ParsedSseEvent]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for event in events {
        bytes.extend_from_slice(&sse::render(event));
    }
    bytes
}

pub(crate) fn backfill_final_usage_batch(
    protocol: &dyn EarlyCommitProtocol,
    batch: &mut StreamBatch,
    start_usage: &serde_json::Value,
) -> bool {
    if !batch.events.iter().all(|event| event.valid_utf8) {
        return false;
    }
    let mut changed = false;
    for event in &mut batch.events {
        changed |= backfill_final_usage(protocol, event, start_usage);
    }
    if changed {
        batch.bytes = render_batch(&mut batch.events);
    }
    changed
}

pub(crate) fn is_start_event(protocol: &dyn EarlyCommitProtocol, event: &ParsedSseEvent) -> bool {
    protocol.is_start_value(
        event.event_name(),
        event.data_values().next().map(|(_, value)| value),
    )
}

pub(crate) fn backfill_final_usage(
    protocol: &dyn EarlyCommitProtocol,
    event: &mut ParsedSseEvent,
    start_usage: &serde_json::Value,
) -> bool {
    let indexes = event
        .data_values()
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mut changed = false;
    for index in indexes {
        let mut value = event.line_value(index).expect("parsed data line").clone();
        if protocol.backfill_final_usage_value(&mut value, start_usage) {
            changed |=
                sse::write_line_json_deferred(event, index, value, SseRewriteStyle::FixedSpace);
        }
    }
    changed
}

impl<E> ExternalEarlyCommitDownstream<E> {
    pub(crate) async fn forward_message_start_batch(&self, events: &mut [ParsedSseEvent]) -> bool {
        let valid_utf8 = events.iter().all(|event| event.valid_utf8);
        if valid_utf8
            && let Some(usage) =
                first_data_value(events).and_then(|value| self.protocol.start_usage_value(value))
        {
            *self.upstream_start_usage.lock() = Some(usage.clone());
        }
        if self
            .message_start_sent
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return !self.downstream_closed();
        }
        if valid_utf8 {
            for event in &mut *events {
                let indexes = event
                    .data_values()
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>();
                for index in indexes {
                    let mut value = event.line_value(index).expect("parsed data line").clone();
                    if self.protocol.zero_start_usage_value(&mut value) {
                        sse::write_line_json_deferred(
                            event,
                            index,
                            value,
                            SseRewriteStyle::FixedSpace,
                        );
                    }
                }
            }
        }
        let sent = self.send(Bytes::from(render_batch(events))).await;
        if sent {
            self.mark_response_committed();
        }
        sent
    }

    #[cfg(test)]
    pub(crate) async fn forward_message_start_parsed(&self, event: &mut ParsedSseEvent) -> bool {
        if let Some(usage) = event
            .data_values()
            .next()
            .and_then(|(_, value)| self.protocol.start_usage_value(value))
        {
            *self.upstream_start_usage.lock() = Some(usage.clone());
        }
        if self
            .message_start_sent
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return !self.downstream_closed();
        }
        let indexes = event
            .data_values()
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        for index in indexes {
            let mut value = event.line_value(index).expect("parsed data line").clone();
            if self.protocol.zero_start_usage_value(&mut value) {
                sse::write_line_json(event, index, value, SseRewriteStyle::FixedSpace);
            }
        }
        let sent = self.send(sse::render(event)).await;
        if sent {
            self.mark_response_committed();
        }
        sent
    }
}

pub(crate) enum EarlyCommitResponseReady<E> {
    Committed,
    Failed(E),
}

pub(crate) struct EarlyCommitTaskGuard(Option<tokio::task::JoinHandle<()>>);

impl EarlyCommitTaskGuard {
    pub(crate) fn new(task: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(task))
    }

    pub(crate) fn detach(&mut self) {
        self.0.take();
    }
}

impl Drop for EarlyCommitTaskGuard {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

/// 后台换池任务的结果：成功时是提交后的上游流，失败时终止错误事件已写入通道。
pub(crate) enum EarlyCommitTail {
    Stream(futures::stream::BoxStream<'static, Result<Bytes, axum::Error>>),
    Done,
}

/// 下游响应：先转发通道里的 message_start / ping，后台任务交回上游流后接着转发它。
/// 响应头由调用方按入口协议配置。
pub(crate) fn early_commit_response(
    builder: axum::http::response::Builder,
    receiver: mpsc::Receiver<Bytes>,
    tail: tokio::sync::oneshot::Receiver<EarlyCommitTail>,
) -> Response {
    enum Phase {
        Channel(
            mpsc::Receiver<Bytes>,
            tokio::sync::oneshot::Receiver<EarlyCommitTail>,
        ),
        Tail(futures::stream::BoxStream<'static, Result<Bytes, axum::Error>>),
        Finished,
    }
    let stream = futures::stream::unfold(Phase::Channel(receiver, tail), |phase| async move {
        let mut phase = phase;
        loop {
            phase = match phase {
                Phase::Channel(mut receiver, mut tail) => {
                    tokio::select! {
                        biased;
                        bytes = receiver.recv() => match bytes {
                            Some(bytes) => {
                                return Some((Ok::<Bytes, axum::Error>(bytes), Phase::Channel(receiver, tail)));
                            }
                            // 发送端全部释放：后台任务已结束，余下内容（若有）在 tail 里。
                            None => match tail.await {
                                Ok(EarlyCommitTail::Stream(stream)) => Phase::Tail(stream),
                                Ok(EarlyCommitTail::Done) | Err(_) => Phase::Finished,
                            },
                        },
                        next = &mut tail => {
                            // 先把通道里已排队的 message_start / ping / 错误事件发完，再接上游流，
                            // 保证下游看到的事件顺序与产生顺序一致。
                            let mut pending = Vec::new();
                            while let Ok(bytes) = receiver.try_recv() {
                                pending.extend_from_slice(&bytes);
                            }
                            let next_phase = match next {
                                Ok(EarlyCommitTail::Stream(stream)) => Phase::Tail(stream),
                                Ok(EarlyCommitTail::Done) | Err(_) => Phase::Finished,
                            };
                            if !pending.is_empty() {
                                return Some((Ok(Bytes::from(pending)), next_phase));
                            }
                            next_phase
                        }
                    }
                }
                Phase::Tail(mut stream) => {
                    return stream.next().await.map(|item| (item, Phase::Tail(stream)));
                }
                Phase::Finished => return None,
            };
        }
    });
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    fn protocol() -> &'static dyn EarlyCommitProtocol {
        crate::platform::adapter(crate::platform::Platform::Claude).early_commit_protocol()
    }

    type TestDownstream = (
        Arc<ExternalEarlyCommitDownstream<&'static str>>,
        mpsc::Receiver<Bytes>,
        oneshot::Receiver<EarlyCommitResponseReady<&'static str>>,
        Arc<AtomicUsize>,
    );

    fn downstream() -> TestDownstream {
        let count = Arc::new(AtomicUsize::new(0));
        let callback_count = count.clone();
        let (ready_sender, ready_receiver) = oneshot::channel();
        let (downstream, receiver) = ExternalEarlyCommitDownstream::new(
            protocol(),
            Arc::new(move || {
                callback_count.fetch_add(1, Ordering::SeqCst);
            }),
            ready_sender,
        );
        (downstream, receiver, ready_receiver, count)
    }

    fn batch(parts: &[&[u8]]) -> StreamBatch {
        let mut events = parts
            .iter()
            .map(|bytes| sse::parse(Bytes::copy_from_slice(bytes)))
            .collect::<Vec<_>>();
        let bytes = render_batch(&mut events);
        StreamBatch {
            events,
            bytes,
            terminate_after_error: false,
        }
    }

    #[test]
    fn batch_start_detection_matches_whole_bytes_first_event_and_first_successful_data() {
        let cases: Vec<Vec<&[u8]>> = vec![
            vec![b"event: other\n\n", b"event: message_start\n\n"],
            vec![b"event: \n\n", b"event: MESSAGE_START\n\n"],
            vec![
                b"data: bad-json\n\n",
                b"data: {\"type\":\"message_start\"}\n\n",
            ],
            vec![b"data: null\n\n", b"data: {\"type\":\"message_start\"}\n\n"],
            vec![b"event: message_start\n\n", b"data: \xff\n\n"],
            vec![],
        ];
        for parts in cases {
            let batch = batch(&parts);
            assert_eq!(
                is_start_batch(protocol(), &batch.events),
                protocol().is_start_event(&batch.bytes)
            );
        }
    }

    #[tokio::test]
    async fn batch_start_has_one_send_and_uses_first_successful_value_across_events() {
        let (downstream, mut receiver, ready, count) = downstream();
        let mut first = batch(&[
            b"event: other\ndata: invalid\n\n",
            b"data: {\"message\":{\"usage\":{\"input_tokens\":11}}}\n\n",
            b"data:\t{\"message\":{\"usage\":null}}\r\n\r\n",
        ]);
        let original = first.bytes.clone();
        let parse_counts = first
            .events
            .iter()
            .map(|event| event.json_parse_count)
            .collect::<Vec<_>>();
        assert!(
            downstream
                .forward_message_start_batch(&mut first.events)
                .await
        );
        assert_eq!(
            receiver.recv().await.unwrap().as_ref(),
            protocol().zero_start_usage(&original)
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(
            downstream.upstream_start_usage(),
            protocol().start_usage(&original)
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(matches!(
            ready.await.unwrap(),
            EarlyCommitResponseReady::Committed
        ));
        assert_eq!(
            first
                .events
                .iter()
                .map(|event| event.json_parse_count)
                .collect::<Vec<_>>(),
            parse_counts
        );
        let mut next = batch(&[b"data: {\"message\":{\"usage\":{\"input_tokens\":22}}}\n\n"]);
        assert!(
            downstream
                .forward_message_start_batch(&mut next.events)
                .await
        );
        assert_eq!(
            downstream.upstream_start_usage(),
            Some(json!({"input_tokens":22}))
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let mut null_first = batch(&[
            b"data: null\n\n",
            b"data: {\"message\":{\"usage\":{\"input_tokens\":99}}}\n\n",
        ]);
        assert!(
            downstream
                .forward_message_start_batch(&mut null_first.events)
                .await
        );
        assert_eq!(
            downstream.upstream_start_usage(),
            Some(json!({"input_tokens":22}))
        );
    }

    #[tokio::test]
    async fn invalid_utf8_batch_preserves_whole_bytes_and_empty_batch_still_commits() {
        let (downstream, mut receiver, ready, count) = downstream();
        let mut invalid = batch(&[
            b"event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":8}}}\n\n",
            b"data: \xff\n\n",
        ]);
        let original = invalid.bytes.clone();
        assert!(
            downstream
                .forward_message_start_batch(&mut invalid.events)
                .await
        );
        assert_eq!(receiver.recv().await.unwrap().as_ref(), original);
        assert!(downstream.upstream_start_usage().is_none());
        assert!(matches!(
            ready.await.unwrap(),
            EarlyCommitResponseReady::Committed
        ));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let (downstream, receiver, ready, count) = self::downstream();
        drop(receiver);
        assert!(downstream.forward_message_start_batch(&mut []).await);
        assert!(downstream.message_start_sent());
        assert!(downstream.response_committed());
        assert!(matches!(
            ready.await.unwrap(),
            EarlyCommitResponseReady::Committed
        ));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn batch_backfill_matches_whole_bytes_and_rejects_partial_invalid_utf8() {
        let cases: Vec<Vec<&[u8]>> = vec![
            vec![
                b"event: first\n\n",
                b"data: {\"type\":\"message_delta\"}\n\n",
                b"data:\t{\"type\":\"message_delta\",\"usage\":{\"input_tokens\":0}}\r\n\r\n",
            ],
            vec![b"data: {\"type\":\"message_delta\"}\n\n", b"data: \xff\n\n"],
            vec![],
        ];
        let start = json!({"input_tokens":13,"cache_read_input_tokens":4});
        for parts in cases {
            let mut batch = batch(&parts);
            let original = batch.bytes.clone();
            let expected = protocol().backfill_final_usage(&original, &start);
            assert_eq!(
                backfill_final_usage_batch(protocol(), &mut batch, &start),
                expected.is_some()
            );
            assert_eq!(batch.bytes, expected.unwrap_or(original));
            assert_eq!(render_batch(&mut batch.events), batch.bytes);
        }
    }

    #[tokio::test]
    async fn only_the_first_start_is_sent_but_each_attempt_updates_usage() {
        let (downstream, mut receiver, ready, count) = downstream();
        let first = Bytes::from_static(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_a\",\"usage\":{\"input_tokens\":10}}}\n\n");
        let second = Bytes::from_static(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_b\",\"usage\":{\"input_tokens\":20}}}\n\n");
        assert!(
            downstream
                .forward_message_start_parsed(&mut sse::parse(first.clone()))
                .await
        );
        assert!(
            downstream
                .forward_message_start_parsed(&mut sse::parse(second))
                .await
        );
        let sent = receiver.recv().await.unwrap();
        assert_eq!(sent.as_ref(), protocol().zero_start_usage(&first));
        assert!(receiver.try_recv().is_err());
        assert!(matches!(
            ready.await.unwrap(),
            EarlyCommitResponseReady::Committed
        ));
        assert_eq!(
            downstream.upstream_start_usage(),
            Some(json!({"input_tokens":20}))
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        downstream.reset_attempt_usage();
        assert!(downstream.upstream_start_usage().is_none());
    }

    #[tokio::test]
    async fn callback_runs_only_after_each_successful_nonempty_send() {
        let (downstream, receiver, _ready, count) = downstream();
        assert!(downstream.send(Bytes::new()).await);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert!(downstream.send(Bytes::from_static(b"one")).await);
        assert!(downstream.send_ping().await);
        assert_eq!(count.load(Ordering::SeqCst), 2);
        drop(receiver);
        assert!(!downstream.send(Bytes::from_static(b"closed")).await);
        assert!(downstream.send(Bytes::new()).await);
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn ready_sender_is_consumed_once_and_failed_start_does_not_commit() {
        let (downstream, receiver, ready, count) = downstream();
        drop(receiver);
        let bytes = Bytes::from_static(
            b"event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":3}}}\n\n",
        );
        assert!(
            !downstream
                .forward_message_start_parsed(&mut sse::parse(bytes))
                .await
        );
        assert!(downstream.message_start_sent());
        assert!(!downstream.response_committed());
        assert!(downstream.fail_before_response_commit("first failure"));
        assert!(!downstream.fail_before_response_commit("second failure"));
        assert!(matches!(
            ready.await.unwrap(),
            EarlyCommitResponseReady::Failed("first failure")
        ));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn parsed_protocol_helpers_preserve_bytes_compatibility_and_parse_count() {
        let cases: &[&[u8]] = &[
            b"event: MESSAGE_START\r\ndata: invalid\r\ndata: {\"message\":{\"usage\":{\"input_tokens\":3}}}\r\n\r\n",
            b"event: other\ndata: null\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{}}}\n\n",
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":0,\"output_tokens\":4}}\n\n",
            b"data: {\"type\":\"message_delta\"}\ndata: {\"type\":\"message_delta\",\"usage\":null}\n\n",
            b"event: message_start\ndata: \xff\n\n",
        ];
        for &bytes in cases {
            let mut event = sse::parse(Bytes::copy_from_slice(bytes));
            assert_eq!(
                is_start_event(protocol(), &event),
                protocol().is_start_event(bytes)
            );
            let count = event.json_parse_count;
            let start = json!({"input_tokens":9,"cache_read_input_tokens":2});
            let changed = backfill_final_usage(protocol(), &mut event, &start);
            let legacy = protocol().backfill_final_usage(bytes, &start);
            assert_eq!(changed, legacy.is_some());
            assert_eq!(
                sse::render(&mut event).as_ref(),
                legacy.as_deref().unwrap_or(bytes)
            );
            if event
                .lines
                .iter()
                .filter(|line| line.data.is_some())
                .count()
                <= 1
            {
                assert_eq!(event.json_parse_count, count);
            }
        }
        let bytes = Bytes::from_static(b"data: {\"type\":\"message_delta\"}\n\n");
        let mut event = sse::parse(bytes.clone());
        assert!(!backfill_final_usage(protocol(), &mut event, &json!({})));
        assert_eq!(sse::render(&mut event), bytes);
        assert!(event.line_value(0).unwrap().get("usage").is_none());
    }

    #[tokio::test]
    async fn queued_channel_bytes_precede_ready_tail_and_builder_headers_are_preserved() {
        let (sender, receiver) = mpsc::channel(16);
        sender.send(Bytes::from_static(b"start")).await.unwrap();
        sender.send(Bytes::from_static(b"ping")).await.unwrap();
        let (tail_sender, tail_receiver) = oneshot::channel();
        let stream =
            futures::stream::iter([Ok::<Bytes, axum::Error>(Bytes::from_static(b"tail"))]).boxed();
        assert!(tail_sender.send(EarlyCommitTail::Stream(stream)).is_ok());
        let response = early_commit_response(
            Response::builder()
                .status(200)
                .header("x-request-id", "test-id"),
            receiver,
            tail_receiver,
        );
        assert_eq!(response.headers()["x-request-id"], "test-id");
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"startpingtail");
        drop(sender);
    }
}
