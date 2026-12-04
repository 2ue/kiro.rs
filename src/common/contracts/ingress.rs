use axum::http::StatusCode;

#[derive(Debug, Clone)]
pub(crate) struct IngressError {
    pub(crate) status: StatusCode,
    pub(crate) error_type: &'static str,
    pub(crate) message: String,
    pub(crate) reason: &'static str,
    pub(crate) original_effort: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct CaptureRequestId(pub String);

pub(crate) struct FeatureOutcome {
    pub(crate) body: bytes::Bytes,
    pub(crate) facts: super::facts::RequestFacts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteFeatureId {
    MissingMaxTokens,
    ReasoningCompat,
    HistorySanitize,
    ThinkingModelName,
    ThinkingTrigger,
    PayloadGuard,
    PayloadShaping,
    ImageProcessing,
    ReturnRequestModel,
    PromptInjection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IngressAction {
    Generate,
    CountTokens,
    ListModels,
    GetModel,
    Hello,
}

pub(crate) struct IngressRoute {
    pub(crate) path: &'static str,
    pub(crate) action: IngressAction,
}

#[derive(Debug, Clone)]
pub(crate) struct ProtocolEndpoint {
    pub(crate) action: IngressAction,
    pub(crate) requested_model: Option<String>,
    pub(crate) stream: bool,
    pub(crate) endpoint_label: String,
    pub(crate) route_prefix: String,
}

pub(crate) struct IngressProbe {
    pub(crate) facts: super::facts::RequestFacts,
    pub(crate) rejection: Option<IngressError>,
    pub(crate) complete_top_level_object: bool,
    pub(crate) max_tokens_present: bool,
}
