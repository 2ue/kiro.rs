#[cfg(test)]
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::sse::ParsedSseEvent;
use crate::common::contracts::stream::{ParsedStreamEvent, StreamEventSemantics};

pub trait StreamTransform: Send {
    #[cfg(test)]
    fn process(&mut self, event: &[u8]) -> Vec<u8>;
    #[cfg(test)]
    fn finish(&mut self) -> Vec<u8>;
    fn process_parsed(&mut self, event: ParsedSseEvent) -> Vec<ParsedSseEvent>;
    fn finish_parsed(&mut self) -> Vec<ParsedSseEvent>;
    fn take_pending_fatal_error(&mut self) -> Option<String>;
}

pub trait StreamSemantics: Send + Sync {
    /// 这个平台的上游流里单个事件最多缓冲多少字节，首个输出之前攒下的内容也按它封顶；
    /// `None` 用调度层的默认值。
    fn max_event_bytes(&self) -> Option<usize> {
        None
    }
    fn downstream_encoder(
        &self,
        _facts: &crate::common::contracts::facts::RequestFacts,
    ) -> Option<Box<dyn crate::common::contracts::stream::DownstreamStreamEncoder>> {
        None
    }
    fn allows_keepalive(&self, _facts: &crate::common::contracts::facts::RequestFacts) -> bool {
        true
    }
    fn stop_after_error_event(&self) -> bool {
        false
    }
    fn requires_terminal_before_eof(&self) -> bool {
        false
    }
    fn allows_incomplete_eof_event(&self) -> bool {
        true
    }
    fn uses_joined_data(&self) -> bool {
        false
    }
    fn inspect(&self, event: ParsedStreamEvent<'_>) -> StreamEventSemantics;
    fn is_done_data(&self, data: &str) -> bool;
    fn estimate_output_tokens(&self, value: &Value) -> i32;
    fn stop_reason(&self, value: &Value) -> Option<String>;
    #[cfg(test)]
    fn has_first_output_chunk(&self, chunk: &Bytes) -> bool;
    #[cfg(test)]
    fn count_events(&self, chunk: &Bytes) -> u32;
    #[cfg(test)]
    fn count_events_before_first_output(&self, chunk: &Bytes) -> u32;
    #[cfg(test)]
    fn estimate_output_chunk(&self, chunk: &Bytes) -> i32;
    #[cfg(test)]
    fn has_terminal_event_chunk(&self, chunk: &Bytes) -> bool;
    #[cfg(test)]
    fn is_terminal_event(&self, event: &[u8]) -> bool;
    #[cfg(test)]
    fn is_error_event(&self, event: &[u8]) -> bool;
    #[cfg(test)]
    fn commits_pre_output_event(&self, event: &[u8]) -> bool;
}
