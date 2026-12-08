use crate::common::contracts::facts::RequestFacts;
use crate::common::contracts::ingress::{FeatureOutcome, IngressError, RouteFeatureId};
use crate::common::contracts::preview::{
    PromptInjectionPreviewInput, PromptInjectionPreviewResult,
};
use crate::config::ResolvedInjections;
use crate::platform::features::{PlatformFuture, PlatformRouteFeatures, RouteFeatureContext};
use bytes::Bytes;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiRouteFeatures;
pub(crate) static GEMINI_ROUTE_FEATURES: GeminiRouteFeatures = GeminiRouteFeatures;

impl PlatformRouteFeatures for GeminiRouteFeatures {
    fn supported(&self) -> &'static [RouteFeatureId] {
        &[RouteFeatureId::ReturnRequestModel]
    }
    fn preview(
        &self,
        _request: &PromptInjectionPreviewInput,
        _injections: &ResolvedInjections,
    ) -> PromptInjectionPreviewResult {
        PromptInjectionPreviewResult {
            applied: Vec::new(),
            external_system: None,
        }
    }
    fn apply<'a>(
        &'a self,
        _context: RouteFeatureContext<'a>,
        body: &'a Bytes,
        facts: &'a RequestFacts,
    ) -> PlatformFuture<'a, Result<FeatureOutcome, IngressError>> {
        Box::pin(async move {
            Ok(FeatureOutcome {
                body: body.clone(),
                facts: facts.clone(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::common::contracts::facts::RequestAction;
    use crate::common::contracts::platform::{IngressProtocol, Platform};
    use crate::common::contracts::preview::{PreviewLanguage, PreviewThinking, PreviewToolChoice};

    #[tokio::test]
    async fn n7_features_retain_request_bytes_and_facts_with_only_model_return_supported() {
        assert_eq!(
            GEMINI_ROUTE_FEATURES.supported(),
            &[RouteFeatureId::ReturnRequestModel],
        );
        let injections = ResolvedInjections::default();
        let preview = GEMINI_ROUTE_FEATURES.preview(
            &PromptInjectionPreviewInput {
                model: "gemini-test-thinking".into(),
                with_system: true,
                with_write_edit: true,
                disable_parallel_tool_use: true,
                tool_choice: PreviewToolChoice::Any,
                thinking: PreviewThinking::Enabled,
                language: PreviewLanguage::Declared,
                stream: true,
            },
            &injections,
        );
        assert!(preview.applied.is_empty());
        assert!(preview.external_system.is_none());
        let body = Bytes::from_static(b"{ \"contents\": [], \"custom\":true }\n");
        let facts = RequestFacts {
            ingress: IngressProtocol::GeminiGenerateContent,
            platform: Platform::Gemini,
            action: RequestAction::Generate,
            requested_model: Some("gemini-test-thinking".into()),
            stream: true,
            max_output_tokens: None,
            top_level_cache_marker: true,
            metadata_conversation_id: Some("opaque".into()),
            endpoint_label: "/gemini/cc/v1beta/models/{model}:streamGenerateContent".into(),
            platform_cache: Arc::new(7_u32),
        };
        let headers = axum::http::HeaderMap::new();
        let outcome = GEMINI_ROUTE_FEATURES
            .apply(
                RouteFeatureContext {
                    headers: &headers,
                    features: crate::config::RouteFeatureSet {
                        history_sanitize: true,
                        thinking_model_name: true,
                        ..Default::default()
                    },
                    injections: &injections,
                    compat_profile: crate::config::CompatProfile::ClaudeCode,
                    resolved_max_output_tokens: Some(123),
                },
                &body,
                &facts,
            )
            .await
            .unwrap();
        assert_eq!(outcome.body, body);
        assert_eq!(outcome.body.as_ptr(), body.as_ptr());
        assert_eq!(outcome.facts.requested_model, facts.requested_model);
        assert_eq!(outcome.facts.max_output_tokens, None);
        assert!(outcome.facts.top_level_cache_marker);
        assert_eq!(
            outcome.facts.metadata_conversation_id,
            facts.metadata_conversation_id
        );
        assert!(Arc::ptr_eq(
            &outcome.facts.platform_cache,
            &facts.platform_cache
        ));
    }
}
