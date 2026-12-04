use std::any::Any;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use axum::http::{Method, Uri};
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::facts::{RequestAction, RequestFacts};
use crate::common::contracts::ingress::{IngressAction, IngressError};
use crate::common::contracts::platform::{IngressProtocol, Platform};
use crate::common::contracts::usage::CacheWriteTtl;
use crate::platform::request_cache::{
    ProjectionRequestCache, RequestCacheCodec, RequestCacheRebind, RequestRoutingView,
};

use super::ingress::GeminiEndpoint;

pub(crate) struct GeminiRequestCache {
    pub(crate) endpoint: GeminiEndpoint,
    pub(crate) downstream_query: Vec<(String, String)>,
    body: Bytes,
    parsed: Arc<Value>,
    rebound: OnceLock<Box<GeminiRequestCache>>,
    #[cfg(test)]
    parses: Arc<AtomicU64>,
}

impl Clone for GeminiRequestCache {
    fn clone(&self) -> Self {
        Self {
            endpoint: self.endpoint.clone(),
            downstream_query: self.downstream_query.clone(),
            body: self.body.clone(),
            parsed: self.parsed.clone(),
            rebound: OnceLock::new(),
            #[cfg(test)]
            parses: self.parses.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiRequestCacheCodec;

pub(crate) static GEMINI_REQUEST_CACHE_CODEC: GeminiRequestCacheCodec = GeminiRequestCacheCodec;

pub(crate) fn from_body_and_endpoint(
    body: &Bytes,
    endpoint: GeminiEndpoint,
) -> Result<GeminiRequestCache, serde_json::Error> {
    let parsed: Value = serde_json::from_slice(body)?;
    if !parsed.is_object() {
        return Err(<serde_json::Error as serde::de::Error>::custom(
            "request body must be a JSON object",
        ));
    }
    Ok(GeminiRequestCache {
        endpoint,
        downstream_query: Vec::new(),
        body: body.clone(),
        parsed: Arc::new(parsed),
        rebound: OnceLock::new(),
        #[cfg(test)]
        parses: Arc::new(AtomicU64::new(1)),
    })
}

pub(crate) fn from_body_and_uri(
    body: &Bytes,
    method: &Method,
    uri: &Uri,
) -> Result<GeminiRequestCache, IngressError> {
    let endpoint = super::ingress::resolve_endpoint(method, uri)?;
    from_body_and_endpoint(body, endpoint)
        .map(|cache| cache.with_downstream_uri(uri))
        .map_err(|_| invalid_body())
}

fn invalid_body() -> IngressError {
    IngressError {
        status: axum::http::StatusCode::BAD_REQUEST,
        error_type: "invalid_request_error",
        message: crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE.to_string(),
        reason: "invalid_json_body",
        original_effort: None,
    }
}

impl GeminiRequestCache {
    pub(crate) fn payload(&self) -> &Value {
        self.parsed.as_ref()
    }
    pub(crate) fn matches_body(&self, body: &Bytes) -> bool {
        self.body == *body
    }

    pub(crate) fn with_query(mut self, query: Vec<(String, String)>) -> Self {
        self.downstream_query = query;
        self
    }
    pub(crate) fn with_downstream_uri(mut self, uri: &Uri) -> Self {
        self.downstream_query =
            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .filter(|(name, _)| name != "key")
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect();
        self
    }

    pub(crate) fn facts(self: Arc<Self>) -> RequestFacts {
        RequestFacts {
            ingress: IngressProtocol::GeminiGenerateContent,
            platform: Platform::Gemini,
            action: match self.endpoint.action {
                IngressAction::Generate => RequestAction::Generate,
                IngressAction::CountTokens => RequestAction::CountTokens,
                IngressAction::ListModels => RequestAction::ListModels,
                IngressAction::GetModel => RequestAction::GetModel,
                IngressAction::Hello => unreachable!("Gemini does not expose hello"),
            },
            requested_model: self.endpoint.requested_model.clone(),
            stream: self.endpoint.stream,
            max_output_tokens: maximum_output(self.payload()),
            top_level_cache_marker: false,
            metadata_conversation_id: None,
            endpoint_label: self.endpoint.endpoint_label.clone(),
            platform_cache: self,
        }
    }

    fn detached_for(&self, body: &Bytes) -> Self {
        #[cfg(test)]
        self.parses.fetch_add(1, Ordering::Relaxed);
        let parsed = serde_json::from_slice::<Value>(body)
            .ok()
            .filter(Value::is_object)
            .unwrap_or(Value::Null);
        Self {
            endpoint: self.endpoint.clone(),
            downstream_query: self.downstream_query.clone(),
            body: body.clone(),
            parsed: Arc::new(parsed),
            rebound: OnceLock::new(),
            #[cfg(test)]
            parses: self.parses.clone(),
        }
    }

    pub(super) fn for_body(&self, body: &Bytes) -> Option<&Self> {
        if self.matches_body(body) {
            return Some(self);
        }
        let next = self
            .rebound
            .get_or_init(|| Box::new(self.detached_for(body)));
        next.matches_body(body).then_some(next.as_ref())
    }
}

pub(crate) fn source(cache: &(dyn Any + Send + Sync)) -> Option<&GeminiRequestCache> {
    cache.downcast_ref::<GeminiRequestCache>()
}

pub(crate) fn payload_from_cache(cache: &(dyn Any + Send + Sync)) -> Option<&Value> {
    source(cache)
        .map(GeminiRequestCache::payload)
        .filter(|value| value.is_object())
}

fn maximum_output(payload: &Value) -> Option<i32> {
    payload
        .pointer("/generationConfig/maxOutputTokens")?
        .as_i64()
        .filter(|n| *n >= 0 && *n <= i64::from(i32::MAX))
        .map(|n| n as i32)
}

impl RequestCacheCodec for GeminiRequestCacheCodec {
    fn routing<'a>(&self, facts: &'a RequestFacts) -> RequestRoutingView<'a> {
        let endpoint = source(facts.platform_cache.as_ref()).map(|cache| &cache.endpoint);
        RequestRoutingView {
            provided_model: None,
            model_hint: facts
                .requested_model
                .as_deref()
                .or_else(|| endpoint.and_then(|e| e.requested_model.as_deref())),
            provided_stream: None,
            stream_hint: Some(endpoint.map_or(facts.stream, |e| e.stream)),
        }
    }

    fn requested_max_tokens(
        &self,
        facts: &RequestFacts,
        _original_body: &Bytes,
        effective_body: &Bytes,
    ) -> Option<i32> {
        source(facts.platform_cache.as_ref())?
            .for_body(effective_body)
            .and_then(|cache| maximum_output(cache.payload()))
    }

    fn stable_conversation_id(&self, facts: &RequestFacts) -> Option<String> {
        payload_from_cache(facts.platform_cache.as_ref())
            .map(super::shaping_inputs::conversation_id)
    }

    fn effective_raw_model(&self, facts: &RequestFacts, _effective_body: &Bytes) -> Option<String> {
        facts
            .requested_model
            .as_deref()
            .map(super::models::normalize)
    }

    fn top_level_cache_marker(&self, _facts: &RequestFacts) -> bool {
        false
    }
    fn top_level_cache_ttl(&self, _facts: &RequestFacts) -> Option<CacheWriteTtl> {
        None
    }

    fn projection_cache(
        &self,
        facts: &RequestFacts,
        effective_body: &Bytes,
    ) -> Option<ProjectionRequestCache> {
        let cache = source(facts.platform_cache.as_ref())?.for_body(effective_body)?;
        if !cache.payload().is_object() {
            return None;
        }
        Some(ProjectionRequestCache {
            platform_cache: Arc::new(cache.clone()),
            model: cache.endpoint.requested_model.clone().unwrap_or_default(),
            provided_typed: true,
        })
    }

    fn known_tool_names(&self, facts: &RequestFacts, effective_body: &Bytes) -> Vec<String> {
        let Some(cache) =
            source(facts.platform_cache.as_ref()).and_then(|cache| cache.for_body(effective_body))
        else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for tool in cache
            .payload()
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for declaration in tool
                .get("functionDeclarations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(name) = declaration
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    && !names.iter().any(|existing| existing == name)
                {
                    names.push(name.to_string());
                }
            }
        }
        names
    }

    fn provided_input_tokens(&self, facts: &RequestFacts) -> Option<i32> {
        payload_from_cache(facts.platform_cache.as_ref()).map(super::shaping_inputs::input_tokens)
    }

    fn raw_input_tokens(&self, body: &Bytes) -> i32 {
        serde_json::from_slice::<Value>(body)
            .ok()
            .filter(Value::is_object)
            .map_or(0, |value| super::shaping_inputs::input_tokens(&value))
    }

    fn provided_breakdown(
        &self,
        _facts: &RequestFacts,
        _effective_body: &Bytes,
    ) -> Option<crate::common::contracts::payload::PayloadByteBreakdown> {
        None
    }

    fn refresh(
        &self,
        facts: &RequestFacts,
        _original_body: &Bytes,
        effective_body: &Bytes,
    ) -> RequestFacts {
        self.rebind_effective(
            facts,
            _original_body,
            effective_body,
            RequestCacheRebind::DeserializeEffective,
        )
    }

    fn rebind_effective(
        &self,
        facts: &RequestFacts,
        original_body: &Bytes,
        effective_body: &Bytes,
        _mode: RequestCacheRebind,
    ) -> RequestFacts {
        let Some(cache) = source(facts.platform_cache.as_ref()) else {
            return facts.clone();
        };
        if cache.matches_body(effective_body) {
            return facts.clone();
        }
        if let Some(cache) = cache.for_body(effective_body) {
            return Arc::new(cache.clone()).facts();
        }
        let _ = original_body;
        Arc::new(cache.detached_for(effective_body)).facts()
    }

    #[cfg(test)]
    fn raw_payload_parse_count(&self, facts: &RequestFacts) -> u64 {
        source(facts.platform_cache.as_ref())
            .map_or(0, |cache| cache.parses.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
#[path = "tests/request_cache.rs"]
mod tests;
