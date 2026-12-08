//! Claude 请求缓存；Any 的具体类型识别集中在本模块。

use std::any::Any;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use bytes::Bytes;

use crate::common::contracts::facts::{PlatformRequestCache, RequestAction, RequestFacts};
use crate::common::contracts::platform::{IngressProtocol, Platform};
use crate::common::contracts::usage::CacheWriteTtl;
use crate::platform::request_cache::{
    ProjectionRequestCache, RequestCacheCodec, RequestCacheRebind, RequestRoutingView,
};

use super::probe::{
    RawMessagesBodyProbe, deserialize_messages_request_with_probe, probe_raw_messages_body,
};
use super::types::MessagesRequest;

#[derive(Clone)]
pub(super) struct ClaudeRequestCache {
    provided_payload: Option<Arc<MessagesRequest>>,
    effective_probe: Option<Arc<RawMessagesBodyProbe>>,
    model_hint: Option<String>,
    stream_hint: Option<bool>,
    raw_projection_payload: OnceLock<Option<Arc<MessagesRequest>>>,
    #[cfg(test)]
    raw_payload_parses: Arc<AtomicU64>,
}

impl ClaudeRequestCache {
    fn new(
        provided_payload: Option<Arc<MessagesRequest>>,
        effective_probe: Option<Arc<RawMessagesBodyProbe>>,
        model_hint: Option<String>,
        stream_hint: Option<bool>,
    ) -> Self {
        Self {
            provided_payload,
            effective_probe,
            model_hint,
            stream_hint,
            raw_projection_payload: OnceLock::new(),
            #[cfg(test)]
            raw_payload_parses: Arc::new(AtomicU64::new(0)),
        }
    }

    fn projection_payload(&self, effective_body: &Bytes) -> Option<Arc<MessagesRequest>> {
        self.provided_payload.clone().or_else(|| {
            self.raw_projection_payload
                .get_or_init(|| {
                    let probe = self
                        .effective_probe
                        .as_deref()
                        .filter(|probe| probe.matches_body(effective_body))?;
                    #[cfg(test)]
                    self.raw_payload_parses.fetch_add(1, Ordering::Relaxed);
                    deserialize_messages_request_with_probe(effective_body, probe)
                        .ok()
                        .map(Arc::new)
                })
                .clone()
        })
    }
}

fn source(cache: &(dyn Any + Send + Sync)) -> Option<&ClaudeRequestCache> {
    cache.downcast_ref::<ClaudeRequestCache>()
}

// 所有旧 shaping 缓存识别暂集中在这里，最后删兼容分支。
pub(super) fn payload_from_cache(cache: &(dyn Any + Send + Sync)) -> Option<&MessagesRequest> {
    source(cache)
        .and_then(|cache| cache.provided_payload.as_deref())
        .or_else(|| cache.downcast_ref::<MessagesRequest>())
        .or_else(|| {
            cache
                .downcast_ref::<Arc<MessagesRequest>>()
                .map(Arc::as_ref)
        })
}

pub(crate) fn facts_from_parts(
    original_body: &Bytes,
    effective_body: &Bytes,
    provided_payload: Option<MessagesRequest>,
    effective_probe: Option<Arc<RawMessagesBodyProbe>>,
    model_hint: Option<String>,
    stream_hint: Option<bool>,
    endpoint_label: String,
) -> RequestFacts {
    facts_from_cache(
        ClaudeRequestCache::new(
            provided_payload.map(Arc::new),
            effective_probe,
            model_hint,
            stream_hint,
        ),
        original_body,
        effective_body,
        endpoint_label,
    )
}

pub(crate) fn eagerly_parse_effective(
    facts: &RequestFacts,
    original_body: &Bytes,
    effective_body: &Bytes,
) -> RequestFacts {
    let Some(cache) = source(facts.platform_cache.as_ref()) else {
        return facts.clone();
    };
    facts_from_cache(
        ClaudeRequestCache::new(
            serde_json::from_slice(effective_body).ok().map(Arc::new),
            cache.effective_probe.clone(),
            cache.model_hint.clone(),
            cache.stream_hint,
        ),
        original_body,
        effective_body,
        facts.endpoint_label.clone(),
    )
}

fn facts_from_cache(
    cache: ClaudeRequestCache,
    original_body: &Bytes,
    effective_body: &Bytes,
    endpoint_label: String,
) -> RequestFacts {
    let requested_model = cache
        .provided_payload
        .as_ref()
        .map(|payload| payload.model.clone())
        .or_else(|| cache.model_hint.clone());
    let stream = cache
        .provided_payload
        .as_ref()
        .map(|payload| payload.stream)
        .or(cache.stream_hint)
        .unwrap_or(false);
    // RequestFacts 保存无需 DOM 的入口提示；完整 original 回退由 trait getter 按需保持。
    let max_output_tokens = cache
        .provided_payload
        .as_ref()
        .and_then(|payload| (payload.max_tokens > 0).then_some(payload.max_tokens))
        .or_else(|| {
            cache
                .effective_probe
                .as_deref()
                .and_then(|probe| probe.max_tokens)
                .filter(|tokens| *tokens > 0 && *tokens <= i64::from(i32::MAX))
                .map(|tokens| tokens as i32)
        });
    let _ = (original_body, effective_body);
    let top_level_cache_marker = cache
        .effective_probe
        .as_deref()
        .is_some_and(|probe| probe.top_level_cache_control);
    let metadata_conversation_id = cache
        .provided_payload
        .as_deref()
        .and_then(super::conversation_id::extract_metadata_conversation_id);
    RequestFacts {
        ingress: IngressProtocol::AnthropicMessages,
        platform: Platform::Claude,
        action: RequestAction::Generate,
        requested_model,
        stream,
        max_output_tokens,
        top_level_cache_marker,
        metadata_conversation_id,
        endpoint_label,
        platform_cache: Arc::new(cache),
    }
}

fn requested_max_tokens(
    cache: &ClaudeRequestCache,
    original_body: &Bytes,
    effective_body: &Bytes,
) -> Option<i32> {
    if let Some(max_tokens) = cache
        .provided_payload
        .as_ref()
        .and_then(|payload| (payload.max_tokens > 0).then_some(payload.max_tokens))
    {
        return Some(max_tokens);
    }
    max_tokens_from_json(effective_body).or_else(|| {
        if original_body == effective_body {
            None
        } else {
            max_tokens_from_json(original_body)
        }
    })
}

fn max_tokens_from_json(body: &Bytes) -> Option<i32> {
    if body.is_empty() {
        return None;
    }
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("max_tokens").and_then(|value| value.as_i64()))
        .filter(|value| *value > 0 && *value <= i32::MAX as i64)
        .map(|value| value as i32)
}

impl RequestCacheCodec for super::ClaudeAdapter {
    fn routing<'a>(&self, facts: &'a RequestFacts) -> RequestRoutingView<'a> {
        let cache = source(facts.platform_cache.as_ref());
        RequestRoutingView {
            provided_model: cache
                .and_then(|cache| cache.provided_payload.as_deref())
                .map(|payload| payload.model.as_str()),
            model_hint: cache.and_then(|cache| cache.model_hint.as_deref()),
            provided_stream: cache
                .and_then(|cache| cache.provided_payload.as_deref())
                .map(|payload| payload.stream),
            stream_hint: cache.and_then(|cache| cache.stream_hint),
        }
    }

    fn requested_max_tokens(
        &self,
        facts: &RequestFacts,
        original_body: &Bytes,
        effective_body: &Bytes,
    ) -> Option<i32> {
        source(facts.platform_cache.as_ref())
            .and_then(|cache| requested_max_tokens(cache, original_body, effective_body))
    }

    fn stable_conversation_id(&self, facts: &RequestFacts) -> Option<String> {
        source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.provided_payload.as_deref())
            .and_then(super::conversation_id::extract_stable_conversation_id)
    }

    fn effective_raw_model(&self, facts: &RequestFacts, effective_body: &Bytes) -> Option<String> {
        let cache = source(facts.platform_cache.as_ref())?;
        let probe = cache
            .effective_probe
            .as_deref()
            .filter(|probe| probe.matches_body(effective_body));
        let fallback_probe = probe_raw_messages_body(effective_body);
        probe
            .or(Some(&fallback_probe))
            .and_then(|probe| probe.model.clone())
    }

    fn top_level_cache_marker(&self, facts: &RequestFacts) -> bool {
        source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.effective_probe.as_deref())
            .is_some_and(|probe| probe.top_level_cache_control)
    }

    fn top_level_cache_ttl(&self, facts: &RequestFacts) -> Option<CacheWriteTtl> {
        source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.effective_probe.as_deref())
            .and_then(|probe| probe.top_level_cache_ttl)
    }

    fn projection_cache(
        &self,
        facts: &RequestFacts,
        effective_body: &Bytes,
    ) -> Option<ProjectionRequestCache> {
        let cache = source(facts.platform_cache.as_ref())?;
        let payload = cache.projection_payload(effective_body)?;
        let model = payload.model.clone();
        let platform_cache: PlatformRequestCache = payload;
        Some(ProjectionRequestCache {
            platform_cache,
            model,
            provided_typed: cache.provided_payload.is_some(),
        })
    }

    fn known_tool_names(&self, facts: &RequestFacts, effective_body: &Bytes) -> Vec<String> {
        source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.projection_payload(effective_body))
            .as_deref()
            .map(super::features::history_sanitize::collect_known_tool_names_from_request)
            .unwrap_or_default()
    }

    fn provided_input_tokens(&self, facts: &RequestFacts) -> Option<i32> {
        source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.provided_payload.as_deref())
            .map(|payload| {
                super::tokens::count_request_tokens(
                    payload.system.as_deref(),
                    &payload.messages,
                    payload.tools.as_deref(),
                ) as i32
            })
    }

    fn raw_input_tokens(&self, body: &Bytes) -> i32 {
        serde_json::from_slice::<MessagesRequest>(body)
            .map(|payload| {
                super::tokens::count_request_tokens(
                    payload.system.as_deref(),
                    &payload.messages,
                    payload.tools.as_deref(),
                ) as i32
            })
            .unwrap_or(0)
    }

    fn provided_breakdown(
        &self,
        facts: &RequestFacts,
        effective_body: &Bytes,
    ) -> Option<crate::common::contracts::payload::PayloadByteBreakdown> {
        source(facts.platform_cache.as_ref())
            .and_then(|cache| cache.provided_payload.as_deref())
            .map(|payload| {
                super::features::payload_guard::breakdown_anthropic_messages_request(
                    payload,
                    effective_body.len(),
                )
            })
    }

    fn refresh(
        &self,
        facts: &RequestFacts,
        original_body: &Bytes,
        effective_body: &Bytes,
    ) -> RequestFacts {
        let Some(cache) = source(facts.platform_cache.as_ref()) else {
            return facts.clone();
        };
        facts_from_cache(
            ClaudeRequestCache::new(
                cache.provided_payload.clone(),
                cache.effective_probe.clone(),
                cache.model_hint.clone(),
                cache.stream_hint,
            ),
            original_body,
            effective_body,
            facts.endpoint_label.clone(),
        )
    }

    fn rebind_effective(
        &self,
        facts: &RequestFacts,
        original_body: &Bytes,
        effective_body: &Bytes,
        mode: RequestCacheRebind,
    ) -> RequestFacts {
        let Some(cache) = source(facts.platform_cache.as_ref()) else {
            return facts.clone();
        };
        let provided_payload = match mode {
            RequestCacheRebind::KeepProvided => cache.provided_payload.clone(),
            RequestCacheRebind::DeserializeEffective => {
                serde_json::from_slice(effective_body).ok().map(Arc::new)
            }
            RequestCacheRebind::RawOnly => None,
        };
        facts_from_cache(
            ClaudeRequestCache::new(
                provided_payload,
                Some(Arc::new(probe_raw_messages_body(effective_body))),
                cache.model_hint.clone(),
                cache.stream_hint,
            ),
            original_body,
            effective_body,
            facts.endpoint_label.clone(),
        )
    }

    #[cfg(test)]
    fn raw_payload_parse_count(&self, facts: &RequestFacts) -> u64 {
        source(facts.platform_cache.as_ref())
            .map(|cache| cache.raw_payload_parses.load(Ordering::Relaxed))
            .unwrap_or(0)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn payload(facts: &RequestFacts) -> Option<&MessagesRequest> {
        source(facts.platform_cache.as_ref())?
            .provided_payload
            .as_deref()
    }

    pub(crate) fn probe(facts: &RequestFacts) -> Option<&RawMessagesBodyProbe> {
        source(facts.platform_cache.as_ref())?
            .effective_probe
            .as_deref()
    }

    fn cache_mut(facts: &mut RequestFacts) -> Option<&mut ClaudeRequestCache> {
        if Arc::get_mut(&mut facts.platform_cache).is_none() {
            let detached = source(facts.platform_cache.as_ref())?.clone();
            facts.platform_cache = Arc::new(detached);
        }
        Arc::get_mut(&mut facts.platform_cache)?.downcast_mut::<ClaudeRequestCache>()
    }

    pub(crate) fn set_payload(facts: &mut RequestFacts, payload: Option<MessagesRequest>) {
        cache_mut(facts)
            .expect("Claude test request cache")
            .provided_payload = payload.map(Arc::new);
    }

    pub(crate) fn set_probe(facts: &mut RequestFacts, probe: Option<Arc<RawMessagesBodyProbe>>) {
        cache_mut(facts)
            .expect("Claude test request cache")
            .effective_probe = probe;
    }

    pub(crate) fn set_model_hint(facts: &mut RequestFacts, hint: Option<String>) {
        cache_mut(facts)
            .expect("Claude test request cache")
            .model_hint = hint;
    }

    pub(crate) fn set_stream_hint(facts: &mut RequestFacts, hint: Option<bool>) {
        cache_mut(facts)
            .expect("Claude test request cache")
            .stream_hint = hint;
    }

    pub(crate) fn payload_mut(facts: &mut RequestFacts) -> Option<&mut MessagesRequest> {
        // Arc<dyn Any> 本身不提供 make_mut：先分离请求缓存，再分离 typed payload。
        cache_mut(facts)?
            .provided_payload
            .as_mut()
            .map(Arc::make_mut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::claude::ClaudeAdapter;

    fn body() -> Bytes {
        Bytes::from_static(
            br#"{"model":"m","max_tokens":8,"messages":[{"role":"user","content":"hello"}],"stream":false}"#,
        )
    }

    fn raw_facts(body: &Bytes) -> RequestFacts {
        let probe = Arc::new(probe_raw_messages_body(body));
        facts_from_parts(
            body,
            body,
            None,
            Some(probe.clone()),
            probe.model.clone(),
            probe.stream,
            "/claude/cc/v1/messages".to_string(),
        )
    }

    #[test]
    fn raw_projection_is_one_shared_parse_across_fact_clones() {
        let body = body();
        let facts = raw_facts(&body);
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&facts), 0);
        let first = ClaudeAdapter.projection_cache(&facts, &body).unwrap();
        assert!(!first.provided_typed);
        for _ in 0..8 {
            let sibling = facts.clone();
            let cache = ClaudeAdapter.projection_cache(&sibling, &body).unwrap();
            assert!(Arc::ptr_eq(&first.platform_cache, &cache.platform_cache));
            ClaudeAdapter.known_tool_names(&sibling, &body);
        }
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&facts), 1);
        let refreshed = ClaudeAdapter.refresh(&facts, &body, &body);
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&refreshed), 0);
        assert!(ClaudeAdapter.projection_cache(&refreshed, &body).is_some());
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&refreshed), 1);
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&facts), 1);
    }

    #[test]
    fn missing_or_mismatched_probe_does_not_count_a_deserialize_attempt() {
        let original = body();
        let equal_copy = Bytes::copy_from_slice(&original);
        let facts = facts_from_parts(
            &equal_copy,
            &equal_copy,
            None,
            Some(Arc::new(probe_raw_messages_body(&original))),
            Some("m".into()),
            Some(false),
            "/claude/cc/v1/messages".to_string(),
        );
        assert!(
            ClaudeAdapter
                .projection_cache(&facts, &equal_copy)
                .is_none()
        );
        assert!(
            ClaudeAdapter
                .projection_cache(&facts, &equal_copy)
                .is_none()
        );
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&facts), 0);
    }

    #[test]
    fn invalid_bound_probe_attempt_is_counted_once_and_none_is_cached() {
        let body = Bytes::from_static(br#"{"model":"m","messages":[],"model":"n"}"#);
        let facts = raw_facts(&body);
        assert!(ClaudeAdapter.projection_cache(&facts, &body).is_none());
        assert!(ClaudeAdapter.projection_cache(&facts, &body).is_none());
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&facts), 1);
    }

    #[test]
    fn maximum_tokens_keeps_provided_effective_original_priority() {
        let provided = body();
        let effective = Bytes::from_static(br#"{"model":"m","max_tokens":64}"#);
        let original = Bytes::from_static(br#"{"model":"m","max_tokens":128}"#);
        let typed = facts_from_parts(
            &original,
            &effective,
            serde_json::from_slice(&provided).ok(),
            None,
            None,
            None,
            "/claude/cc/v1/messages".to_string(),
        );
        assert_eq!(
            ClaudeAdapter.requested_max_tokens(&typed, &original, &effective),
            Some(8)
        );
        let raw = raw_facts(&effective);
        assert_eq!(
            ClaudeAdapter.requested_max_tokens(&raw, &original, &effective),
            Some(64)
        );
        let invalid = Bytes::from_static(br#"{"model":"m","max_tokens":2147483648}"#);
        let facts = raw_facts(&invalid);
        assert_eq!(
            ClaudeAdapter.requested_max_tokens(&facts, &original, &invalid),
            Some(128)
        );
        assert_eq!(
            ClaudeAdapter.requested_max_tokens(&facts, &invalid, &invalid),
            None
        );
    }

    #[test]
    fn raw_lazy_parse_does_not_enable_the_provided_only_conversation_getter() {
        let body = body();
        let raw = raw_facts(&body);
        assert_eq!(ClaudeAdapter.stable_conversation_id(&raw), None);
        let projection = ClaudeAdapter.projection_cache(&raw, &body).unwrap();
        assert!(
            payload_from_cache(projection.platform_cache.as_ref())
                .and_then(super::super::conversation_id::extract_stable_conversation_id)
                .is_some()
        );
        assert_eq!(ClaudeAdapter.stable_conversation_id(&raw), None);
        let typed = facts_from_parts(
            &body,
            &body,
            serde_json::from_slice(&body).ok(),
            None,
            None,
            None,
            "/claude/cc/v1/messages".to_string(),
        );
        assert!(ClaudeAdapter.stable_conversation_id(&typed).is_some());
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&typed), 0);
    }

    #[test]
    fn effective_rebind_keeps_regular_deserialization_and_resets_lazy_state() {
        let original = body();
        let facts = raw_facts(&original);
        assert!(ClaudeAdapter.projection_cache(&facts, &original).is_some());
        let mut nested = "\"deep\"".to_string();
        for _ in 0..140 {
            nested = format!("[{nested}]");
        }
        let effective = Bytes::from(format!(
            "{{\"model\":\"deep\",\"max_tokens\":0,\"messages\":[{{\"role\":\"user\",\"content\":{nested}}}]}}"
        ));
        assert!(serde_json::from_slice::<MessagesRequest>(&effective).is_err());
        let rebound = ClaudeAdapter.rebind_effective(
            &facts,
            &original,
            &effective,
            RequestCacheRebind::DeserializeEffective,
        );
        assert!(test_support::payload(&rebound).is_none());
        assert!(
            test_support::probe(&rebound)
                .unwrap()
                .matches_body(&effective)
        );
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&rebound), 0);
        assert_eq!(
            ClaudeAdapter.requested_max_tokens(&rebound, &original, &effective),
            Some(8)
        );
        let projection = ClaudeAdapter
            .projection_cache(&rebound, &effective)
            .unwrap();
        assert_eq!(projection.model, "deep");
        assert!(!projection.provided_typed);
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&rebound), 1);
        assert_eq!(ClaudeAdapter.raw_payload_parse_count(&facts), 1);
    }

    #[test]
    fn typed_mutation_detaches_from_sibling_and_getters_read_the_live_value() {
        let body = body();
        let mut facts = facts_from_parts(
            &body,
            &body,
            serde_json::from_slice(&body).ok(),
            None,
            Some("hint".into()),
            Some(true),
            "/claude/cc/v1/messages".to_string(),
        );
        let sibling = facts.clone();
        let payload = test_support::payload_mut(&mut facts).unwrap();
        payload.model = "changed".into();
        payload.stream = true;
        let routing = ClaudeAdapter.routing(&facts);
        assert_eq!(routing.provided_model, Some("changed"));
        assert_eq!(routing.model_hint, Some("hint"));
        assert!(routing.is_stream());
        let sibling_routing = ClaudeAdapter.routing(&sibling);
        assert_eq!(sibling_routing.provided_model, Some("m"));
        assert!(!sibling_routing.is_stream());
    }
}
