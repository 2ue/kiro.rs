use std::any::Any;

use axum::{extract::Request, response::Response};

use crate::common::contracts::ingress::IngressError;
use crate::common::contracts::models::{CatalogModel, ModelCapabilityItem};
use crate::config::{ImageProcessingConfig, ResolvedInjections};

use super::features::PlatformFuture;

pub(crate) type LocalRequest = Box<dyn Any + Send>;
pub(crate) type CountTokensResultObserver<'a> =
    dyn Fn(Option<&str>, &str, &str, i32) + Send + Sync + 'a;

pub(crate) use crate::common::contracts::models::ModelListQuery;

pub(crate) struct CountTokensContext<'a> {
    pub(crate) endpoint: &'a str,
    pub(crate) capture_request_id: Option<&'a str>,
    pub(crate) injections: &'a ResolvedInjections,
    pub(crate) apply_prompt_injections: bool,
    pub(crate) image_processing: Option<ImageProcessingConfig>,
    pub(crate) record_result: &'a CountTokensResultObserver<'a>,
}

pub(crate) trait LocalEndpointRenderer: Send + Sync {
    fn listed_models(&self, entries: &[ModelCapabilityItem]) -> Vec<CatalogModel>;
    fn listed_model(
        &self,
        entries: &[ModelCapabilityItem],
        requested: &str,
    ) -> Option<CatalogModel>;
    fn models_list(&self, entries: Vec<CatalogModel>, query: &ModelListQuery) -> Response;
    fn model_get(&self, entry: CatalogModel) -> Response;
    fn decode_count_tokens<'a>(
        &'a self,
        request: Request,
    ) -> PlatformFuture<'a, Result<LocalRequest, Response>>;
    fn count_tokens<'a>(
        &'a self,
        context: CountTokensContext<'a>,
        input: LocalRequest,
    ) -> PlatformFuture<'a, Result<Response, IngressError>>;
}
