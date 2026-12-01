use super::platform::{IngressProtocol, Platform};
use std::any::Any;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestAction {
    Generate,
    CountTokens,
    ListModels,
    GetModel,
}

pub type PlatformRequestCache = Arc<dyn Any + Send + Sync>;

#[derive(Clone)]
pub struct RequestFacts {
    pub ingress: IngressProtocol,
    pub platform: Platform,
    pub action: RequestAction,
    pub requested_model: Option<String>,
    pub stream: bool,
    pub max_output_tokens: Option<i32>,
    pub top_level_cache_marker: bool,
    pub metadata_conversation_id: Option<String>,
    pub endpoint_label: String,
    pub platform_cache: PlatformRequestCache,
}
