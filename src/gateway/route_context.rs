//! 路由入口检查与请求运行配置快照。

use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::Response,
};
use parking_lot::Mutex;

use super::envelope;
use crate::config::*;

use super::state::AppState;

#[derive(Debug, Clone)]
pub(crate) struct RequestRuntimeConfig {
    compiled_routes: Arc<CompiledRoutes>,
    shaping_routes: Vec<crate::shaping::policy::CompiledShapingPair>,
    pub(crate) compat_profile: CompatProfile,
    pub(crate) model_mapping: ModelMappingConfig,
    pub(crate) payload_guard_enabled: bool,
    pub(crate) payload_guard_mode: PayloadGuardMode,
    pub(crate) payload_guard_max_bytes: usize,
    pub(crate) payload_guard_safety_margin_bytes: usize,
    pub(crate) payload_guard_trim_history: bool,
    pub(crate) payload_guard_external_enabled: bool,
    stream_pre_output_hold_secs: u64,
    pub(crate) inference_upstream_max_attempts: u32,
    image_processing: ImageProcessingConfig,
    pub(crate) prompt_injection: PromptInjectionConfig,
    pub(crate) route_features: RouteFeaturesConfig,
    missing_max_tokens: MissingMaxTokensConfig,
    local_request_compat: crate::config::LocalRequestCompatConfig,
    payload_shaping: PayloadShapingConfig,
    pub(crate) accounts: AccountsConfig,
}

impl RequestRuntimeConfig {
    pub(crate) fn attempt_limit_for(&self, endpoint: &str) -> u32 {
        self.compiled_routes
            .match_endpoint(endpoint)
            .and_then(|route| route.config.retry_max_attempts)
            .map_or(self.inference_upstream_max_attempts, |limit| {
                limit.min(self.inference_upstream_max_attempts)
            })
    }

    pub(crate) fn compiled_route(&self, endpoint: &str) -> (Arc<CompiledRoutes>, usize) {
        let route_index = self
            .compiled_routes
            .match_endpoint_or_default(endpoint)
            .and_then(|matched| {
                self.compiled_routes
                    .routes
                    .iter()
                    .position(|route| std::ptr::eq(route, matched))
            })
            .unwrap_or(0);
        (self.compiled_routes.clone(), route_index)
    }

    /// `endpoint` 上生效的路由功能。
    pub(crate) fn route_features_for(&self, endpoint: &str) -> RouteFeatureSet {
        self.compiled_routes
            .match_endpoint(endpoint)
            .map(|route| route.features)
            .unwrap_or_default()
    }

    /// `endpoint` 上允许注入的项。
    pub(crate) fn injections_for(&self, endpoint: &str) -> crate::config::ResolvedInjections {
        self.compiled_routes
            .match_endpoint(endpoint)
            .map(|route| route.injections.clone())
            .unwrap_or_default()
    }

    /// 账号流式首输出前的静默保留窗口；0 表示一直保留到首个语义输出。
    pub(crate) fn external_stream_pre_output_hold(&self) -> Option<Duration> {
        (self.stream_pre_output_hold_secs > 0)
            .then(|| Duration::from_secs(self.stream_pre_output_hold_secs))
    }

    #[cfg(test)]
    pub(crate) fn from_app_state(state: &AppState) -> Self {
        Self::from_config(&state.runtime.snapshot())
    }

    pub(crate) fn from_config(config: &Config) -> Self {
        let compiled_routes = config
            .compiled_routes
            .clone()
            .unwrap_or_else(|| Arc::new(config.routes.compile_with_config(config)));
        let shaping_routes = compiled_routes
            .routes
            .iter()
            .map(|route| crate::shaping::policy::CompiledShapingPair::new(&route.cache_policy))
            .collect();
        Self {
            compiled_routes,
            shaping_routes,
            compat_profile: config.compat_profile,
            model_mapping: config.model_mapping.clone().normalized(),
            payload_guard_enabled: config
                .route_features
                .defaults
                .payload_guard
                .map(|guard| guard.enabled)
                .unwrap_or(false),
            payload_guard_mode: config
                .route_features
                .defaults
                .payload_guard
                .map(|guard| guard.mode)
                .unwrap_or(Default::default()),
            payload_guard_max_bytes: config
                .route_features
                .defaults
                .payload_guard
                .map(|guard| guard.max_bytes)
                .unwrap_or(0),
            payload_guard_safety_margin_bytes: config
                .route_features
                .defaults
                .payload_guard
                .map(|guard| guard.safety_margin_bytes)
                .unwrap_or(0),
            payload_guard_trim_history: config
                .route_features
                .defaults
                .payload_guard
                .map(|guard| guard.trim_history)
                .unwrap_or(false),
            payload_guard_external_enabled: config
                .route_features
                .defaults
                .payload_guard
                .map(|guard| guard.external_enabled)
                .unwrap_or(false),
            stream_pre_output_hold_secs: config
                .stream_pre_output_hold_secs
                .min(crate::config::STREAM_PRE_OUTPUT_HOLD_MAX_SECS),
            inference_upstream_max_attempts: config.inference_upstream_max_attempts.clamp(1, 10),
            image_processing: config
                .route_features
                .defaults
                .image_processing
                .unwrap_or_default()
                .normalized(),
            prompt_injection: config.prompt_injection.clone().normalized(),
            route_features: config.route_features.clone().normalized(),
            missing_max_tokens: config
                .route_features
                .defaults
                .missing_max_tokens
                .unwrap_or_default()
                .normalized(),
            local_request_compat: config
                .route_features
                .defaults
                .reasoning_compat
                .unwrap_or_default(),
            payload_shaping: config
                .route_features
                .defaults
                .payload_shaping
                .unwrap_or_default(),
            accounts: {
                let mut accounts = config.accounts.clone();
                accounts.routes = config.routes.clone();
                accounts.transport_proxy_url = config.proxy_url.clone();
                accounts.transport_proxy_username = config.proxy_username.clone();
                accounts.transport_proxy_password = config.proxy_password.clone();
                accounts
            },
        }
    }

    fn effective_payload_guard_max_bytes(&self) -> usize {
        const MIN_EFFECTIVE_LIMIT_BYTES: usize = 64 * 1024;
        let max_bytes = self.payload_guard_max_bytes;
        if max_bytes == 0 || self.payload_guard_safety_margin_bytes == 0 {
            return max_bytes;
        }
        if max_bytes <= MIN_EFFECTIVE_LIMIT_BYTES {
            return max_bytes;
        }
        let margin = self
            .payload_guard_safety_margin_bytes
            .min(max_bytes.saturating_sub(MIN_EFFECTIVE_LIMIT_BYTES));
        max_bytes.saturating_sub(margin)
    }

    pub(crate) fn payload_guard_config(&self) -> PayloadGuardConfig {
        PayloadGuardConfig {
            enabled: self.payload_guard_enabled,
            max_bytes: self.effective_payload_guard_max_bytes(),
            trim_history: self.payload_guard_trim_history,
            shaping: self.payload_shaping,
        }
    }

    pub(crate) fn initial_payload_guard_config(&self) -> PayloadGuardConfig {
        match self.payload_guard_mode {
            PayloadGuardMode::Preemptive => self.payload_guard_config(),
            PayloadGuardMode::OnTooLong => PayloadGuardConfig {
                enabled: self.payload_guard_enabled,
                max_bytes: 0,
                trim_history: false,
                shaping: self.payload_shaping,
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn too_long_retry_enabled(&self) -> bool {
        self.payload_guard_mode == PayloadGuardMode::OnTooLong
            && self.payload_guard_enabled
            && self.payload_guard_max_bytes > 0
    }

    #[cfg(test)]
    pub(crate) fn cache_policy_for_path(&self, path: &str) -> ResolvedCacheRoutePolicy {
        self.compiled_routes
            .match_endpoint_or_default(path)
            .expect("builtin default route")
            .cache_policy
            .clone()
    }
    pub(crate) fn shaping_policy_for_path(
        &self,
        path: &str,
        stream: bool,
    ) -> Arc<crate::shaping::policy::ResolvedShapingPolicy> {
        let matched = self
            .compiled_routes
            .match_endpoint_or_default(path)
            .expect("builtin default route");
        let index = self
            .compiled_routes
            .routes
            .iter()
            .position(|route| std::ptr::eq(route, matched))
            .expect("compiled route index");
        self.shaping_routes[index].for_stream(stream)
    }
}

pub(crate) fn request_runtime_config(state: &AppState) -> Arc<RequestRuntimeConfig> {
    let (config, generation) = state.runtime.snapshot_with_generation();
    let key = RequestRuntimeConfigCacheKey {
        runtime: Arc::as_ptr(&state.runtime) as usize,
        generation,
    };
    {
        let cache = REQUEST_RUNTIME_CONFIG_CACHE.lock();
        if let Some((_, cached)) = cache.iter().find(|(cached_key, _)| *cached_key == key) {
            return cached.clone();
        }
    }
    let built = Arc::new(RequestRuntimeConfig::from_config(&config));
    let mut cache = REQUEST_RUNTIME_CONFIG_CACHE.lock();
    // Entries of older generations are never asked for again.
    cache.retain(|(cached_key, _)| {
        cached_key.runtime != key.runtime || cached_key.generation == key.generation
    });
    if cache.len() >= REQUEST_RUNTIME_CONFIG_CACHE_MAX {
        cache.remove(0);
    }
    cache.push((key, built.clone()));
    built
}

const REQUEST_RUNTIME_CONFIG_CACHE_MAX: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RequestRuntimeConfigCacheKey {
    runtime: usize,
    generation: u64,
}

type RequestRuntimeConfigCacheEntry = (RequestRuntimeConfigCacheKey, Arc<RequestRuntimeConfig>);

static REQUEST_RUNTIME_CONFIG_CACHE: std::sync::LazyLock<
    Mutex<Vec<RequestRuntimeConfigCacheEntry>>,
> = std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

pub async fn route_middleware(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let endpoint = request
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map(|uri| uri.0.path())
        .unwrap_or_else(|| request.uri().path());
    if !state
        .runtime
        .snapshot()
        .compiled_routes
        .as_ref()
        .is_some_and(|routes| {
            routes.endpoint_enabled_for_platform(state.adapter.platform(), endpoint)
        })
    {
        if state.adapter.platform() == crate::common::contracts::platform::Platform::Claude {
            return envelope::error_response(
                StatusCode::NOT_FOUND,
                "not_found_error",
                format!("route is not configured or disabled: {endpoint}"),
            );
        }
        return super::admission::platform_error_response(
            state.adapter.platform(),
            StatusCode::NOT_FOUND,
            "not_found_error",
            crate::common::public_error::PUBLIC_MODEL_UNAVAILABLE_MESSAGE,
            &envelope::request_id(),
            [],
        );
    }
    next.run(request).await
}

#[test]
fn route_retry_budget_uses_the_request_snapshot_and_never_raises_the_global_cap() {
    let mut config = Config::default();
    config.inference_upstream_max_attempts = 4;
    let before = RequestRuntimeConfig::from_config(&config);
    config
        .routes
        .routes
        .iter_mut()
        .find(|r| r.prefix == "/claude/cc")
        .unwrap()
        .retry_max_attempts = Some(2);
    let limited = RequestRuntimeConfig::from_config(&config);
    let endpoint = "/claude/cc/v1/messages";
    assert_eq!(before.attempt_limit_for(endpoint), 4);
    assert_eq!(limited.attempt_limit_for(endpoint), 2);
    assert_eq!(limited.attempt_limit_for("/claude/v1/messages"), 4);
    config.inference_upstream_max_attempts = 1;
    assert_eq!(
        RequestRuntimeConfig::from_config(&config).attempt_limit_for(endpoint),
        1
    );
}
