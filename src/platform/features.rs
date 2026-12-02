use std::{future::Future, pin::Pin};

use axum::http::HeaderMap;
use bytes::Bytes;

pub(crate) use crate::common::contracts::ingress::{FeatureOutcome, RouteFeatureId};
use crate::common::contracts::preview::{
    PromptInjectionPreviewInput, PromptInjectionPreviewResult,
};
use crate::common::contracts::{facts::RequestFacts, ingress::IngressError};
use crate::config::{CompatProfile, ResolvedInjections, RouteFeatureSet, ThinkingTriggerMode};

pub(crate) type PlatformFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) struct RouteFeatureContext<'a> {
    pub(crate) headers: &'a HeaderMap,
    pub(crate) features: RouteFeatureSet,
    pub(crate) injections: &'a ResolvedInjections,
    pub(crate) compat_profile: CompatProfile,
    pub(crate) resolved_max_output_tokens: Option<i32>,
}

pub(crate) trait PlatformRouteFeatures: Send + Sync {
    fn supported(&self) -> &'static [RouteFeatureId];
    fn preview(
        &self,
        request: &PromptInjectionPreviewInput,
        injections: &ResolvedInjections,
    ) -> PromptInjectionPreviewResult;

    fn apply<'a>(
        &'a self,
        context: RouteFeatureContext<'a>,
        body: &'a Bytes,
        facts: &'a RequestFacts,
    ) -> PlatformFuture<'a, Result<FeatureOutcome, IngressError>>;
}

impl RouteFeatureContext<'_> {
    pub(crate) fn retain_supported(&mut self, supported: &[RouteFeatureId]) {
        if !supported.contains(&RouteFeatureId::MissingMaxTokens) {
            self.features.missing_max_tokens = None;
        }
        if !supported.contains(&RouteFeatureId::ReasoningCompat) {
            self.features.reasoning_compat = None;
        }
        if !supported.contains(&RouteFeatureId::HistorySanitize) {
            self.features.history_sanitize = false;
        }
        if !supported.contains(&RouteFeatureId::ThinkingModelName) {
            self.features.thinking_model_name = false;
        }
        if !supported.contains(&RouteFeatureId::ThinkingTrigger) {
            self.features.thinking_trigger = ThinkingTriggerMode::Off;
        }
        if !supported.contains(&RouteFeatureId::PayloadGuard) {
            self.features.payload_guard = None;
        }
        if !supported.contains(&RouteFeatureId::PayloadShaping) {
            self.features.payload_shaping = None;
        }
        if !supported.contains(&RouteFeatureId::ImageProcessing) {
            self.features.image_processing = None;
        }
        if !supported.contains(&RouteFeatureId::ReturnRequestModel) {
            self.features.return_request_model = false;
        }
    }
}
