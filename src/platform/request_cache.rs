//! 平台请求缓存的中立读取边界，核心不识别具体协议类型。

use bytes::Bytes;

use crate::common::contracts::facts::{PlatformRequestCache, RequestFacts};
use crate::common::contracts::usage::CacheWriteTtl;

#[derive(Debug, Clone, Copy)]
pub(crate) struct RequestRoutingView<'a> {
    pub(crate) provided_model: Option<&'a str>,
    pub(crate) model_hint: Option<&'a str>,
    pub(crate) provided_stream: Option<bool>,
    pub(crate) stream_hint: Option<bool>,
}

impl RequestRoutingView<'_> {
    pub(crate) fn requested_model(&self) -> Option<&str> {
        self.provided_model.or(self.model_hint)
    }

    pub(crate) fn is_stream(&self) -> bool {
        self.provided_stream.or(self.stream_hint).unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum RequestCacheRebind {
    KeepProvided,
    DeserializeEffective,
    RawOnly,
}

pub(crate) struct ProjectionRequestCache {
    pub(crate) platform_cache: PlatformRequestCache,
    pub(crate) model: String,
    pub(crate) provided_typed: bool,
}

pub(crate) trait RequestCacheCodec: Send + Sync {
    fn routing<'a>(&self, facts: &'a RequestFacts) -> RequestRoutingView<'a>;
    fn requested_max_tokens(
        &self,
        facts: &RequestFacts,
        original_body: &Bytes,
        effective_body: &Bytes,
    ) -> Option<i32>;
    fn stable_conversation_id(&self, facts: &RequestFacts) -> Option<String>;
    fn effective_raw_model(&self, facts: &RequestFacts, effective_body: &Bytes) -> Option<String>;
    fn top_level_cache_marker(&self, facts: &RequestFacts) -> bool;
    fn top_level_cache_ttl(&self, facts: &RequestFacts) -> Option<CacheWriteTtl>;
    fn projection_cache(
        &self,
        facts: &RequestFacts,
        effective_body: &Bytes,
    ) -> Option<ProjectionRequestCache>;
    fn known_tool_names(&self, facts: &RequestFacts, effective_body: &Bytes) -> Vec<String>;
    fn provided_input_tokens(&self, facts: &RequestFacts) -> Option<i32>;
    fn raw_input_tokens(&self, body: &Bytes) -> i32;
    fn provided_breakdown(
        &self,
        facts: &RequestFacts,
        effective_body: &Bytes,
    ) -> Option<crate::common::contracts::payload::PayloadByteBreakdown>;
    fn refresh(
        &self,
        facts: &RequestFacts,
        original_body: &Bytes,
        effective_body: &Bytes,
    ) -> RequestFacts;
    fn rebind_effective(
        &self,
        facts: &RequestFacts,
        original_body: &Bytes,
        effective_body: &Bytes,
        mode: RequestCacheRebind,
    ) -> RequestFacts;
    #[cfg(test)]
    fn raw_payload_parse_count(&self, facts: &RequestFacts) -> u64;
}
