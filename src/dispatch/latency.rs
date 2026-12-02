//! 调度职责：latency。

use super::*;

#[derive(Debug, Default)]
pub struct ExternalLatencyTraceState {
    pub(super) upstream_header_ms: AtomicU64,
    pub(super) downstream_first_byte_ms: AtomicU64,
    pub(super) first_upstream_chunk_ms: AtomicU64,
    pub(super) first_output_delta_ms: AtomicU64,
    pub(super) stream_gap_to_first_output_ms: AtomicU64,
    pub(super) chunks_before_first_output: AtomicU64,
    pub(super) events_before_first_output: AtomicU64,
}

impl ExternalLatencyTraceState {
    pub(super) fn elapsed_ms(started_at: Instant) -> u64 {
        started_at.elapsed().as_millis().max(1) as u64
    }

    fn store_once(field: &AtomicU64, value: u64) {
        if field.load(Ordering::Relaxed) > 0 {
            return;
        }
        let _ = field.compare_exchange(0, value, Ordering::AcqRel, Ordering::Acquire);
    }

    pub(super) fn mark_upstream_header(&self, started_at: Instant) {
        Self::store_once(&self.upstream_header_ms, Self::elapsed_ms(started_at));
    }

    pub(super) fn mark_downstream_first_byte(&self, started_at: Instant) {
        Self::store_once(&self.downstream_first_byte_ms, Self::elapsed_ms(started_at));
    }

    pub(super) fn mark_first_upstream_chunk(&self, started_at: Instant) {
        Self::store_once(&self.first_upstream_chunk_ms, Self::elapsed_ms(started_at));
    }

    pub(super) fn mark_first_output(
        &self,
        elapsed_ms: u64,
        chunks_before: u32,
        events_before: u32,
    ) {
        Self::store_once(&self.first_output_delta_ms, elapsed_ms);
        self.chunks_before_first_output
            .store(chunks_before as u64, Ordering::Release);
        self.events_before_first_output
            .store(events_before as u64, Ordering::Release);
        if let Some(first_chunk_ms) = load_nonzero(&self.first_upstream_chunk_ms) {
            self.stream_gap_to_first_output_ms
                .store(elapsed_ms.saturating_sub(first_chunk_ms), Ordering::Release);
        }
    }

    pub(super) fn snapshot(&self) -> Option<UsageLatencyTrace> {
        let first_output_delta_ms = load_nonzero(&self.first_output_delta_ms);
        let trace = UsageLatencyTrace {
            inference_attempts: None,
            capacity_weight_units: None,
            estimated_input_tokens: None,
            payload_guard_ms: None,
            upstream_header_ms: load_nonzero(&self.upstream_header_ms),
            credential_dispatch_elapsed_ms: None,
            upstream_header_wait_ms: None,
            downstream_first_byte_ms: load_nonzero(&self.downstream_first_byte_ms),
            first_upstream_chunk_ms: load_nonzero(&self.first_upstream_chunk_ms),
            first_output_delta_ms,
            first_thinking_delta_ms: None,
            first_visible_text_delta_ms: None,
            stream_gap_to_first_output_ms: load_nonzero(&self.stream_gap_to_first_output_ms),
            chunks_before_first_output: first_output_delta_ms
                .map(|_| self.chunks_before_first_output.load(Ordering::Acquire) as u32),
            events_before_first_output: first_output_delta_ms
                .map(|_| self.events_before_first_output.load(Ordering::Acquire) as u32),
            upstream_bytes_before_first_output: None,
            upstream_frames_before_first_output: None,
            upstream_events_before_first_output: None,
            upstream_frames_without_downstream_events_before_first_output: None,
            upstream_pending_chunks_before_first_output: None,
            upstream_frame_decode_errors_before_first_output: None,
            upstream_event_parse_errors_before_first_output: None,
            upstream_event_types_before_first_output: None,
            stream_retry_attempts: None,
            stream_retry_reasons: None,
            stream_retry_dispatch_failures: None,
            client_dropped_ms: None,
            terminal_reason: None,
            upstream_message_status: None,
            saw_upstream_completed: None,
            stop_reason_source: None,
            suspected_intent_preamble_end_turn: None,
            intent_preamble_risk: None,
            suspected_tool_context_leak_end_turn: None,
            tool_context_leak_markers: None,
            suppressed_tool_context_leak_blocks: None,
            suppressed_tool_context_leak_chars: None,
            suppressed_tool_context_leak_kinds: None,
            assistant_tail_intent_hint: None,
            end_turn_anomaly_reason: None,
            end_turn_anomaly_risk: None,
            upstream_eof_without_completed: None,
            last_upstream_event_type: None,
            last_upstream_events: None,
            saw_upstream_assistant_response: None,
            saw_upstream_tool_use: None,
            saw_upstream_metadata: None,
            last_assistant_content_chars: None,
            filtered_trivial_text_blocks: None,
            filtered_trivial_text_chars: None,
            tool_choice_violation: None,
            dropped_tool_uses: None,
            websearch_mode: None,
            web_search_requests: None,
        };
        (!trace.is_empty()).then_some(trace)
    }
}

fn load_nonzero(value: &AtomicU64) -> Option<u64> {
    let value = value.load(Ordering::Acquire);
    (value > 0).then_some(value)
}

pub(super) fn external_usage_latency_trace(route: &DispatchRequest) -> UsageLatencyTrace {
    let mut latency_trace = route.latency_trace.snapshot().unwrap_or_default();
    latency_trace.inference_attempts = Some(route.ctx.budget.snapshot());
    latency_trace.credential_dispatch_elapsed_ms =
        route.ctx.budget.credential_dispatch_elapsed_ms();
    latency_trace.upstream_header_wait_ms = route.ctx.budget.upstream_header_wait_ms();
    latency_trace
}
