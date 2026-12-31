//! Anthropic API 路由配置

use std::sync::Arc;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};

use crate::common::auth::RequestApiKeyStore;
use crate::external_pool::ExternalPoolManager;
use crate::kiro::provider::KiroProvider;
use crate::model::config::{
    BodyConversionConfig, CachePolicyConfig, CompatProfile, Config, ExternalPoolsConfig,
    ImageProcessingConfig, MissingMaxTokensConfig, ModelMappingConfig, ModelResolutionMode,
    PayloadGuardMode, PayloadShapingConfig, PromptCacheCreationControlConfig,
    PromptCacheSimulationMode, PromptInjectionConfig, ReportedUsageConfig, RouteFeaturesConfig,
    ToolFormatDebugConfig,
};

use super::{
    envelope,
    files::{
        MAX_FILE_UPLOAD_BODY_SIZE, delete_file, delete_file_dfcache, get_file, get_file_content,
        get_file_content_dfcache, get_file_dfcache, list_files, upload_file,
    },
    handlers::{
        count_tokens, count_tokens_cc, count_tokens_dfcache, count_tokens_ha, count_tokens_na,
        get_model, get_model_dfcache, get_models, get_models_dfcache, post_messages,
        post_messages_cc, post_messages_dfcache, post_messages_ha, post_messages_na,
    },
    middleware::{AppState, auth_middleware, capture_http_ingress, cors_layer},
    model_capabilities::ModelCapabilitiesCatalog,
    openai::{
        post_chat_completions, post_chat_completions_cc, post_chat_completions_dfcache,
        post_chat_completions_ha, post_chat_completions_na, post_responses, post_responses_cc,
        post_responses_dfcache, post_responses_ha, post_responses_na,
    },
    pricing::PricingCatalog,
    prompt_cache::{PromptCacheBounds, PromptCacheTracker},
    prompt_cache_creation_control::PromptCacheCreationController,
    request_admission::{
        RequestAdmissionController, RequestAdmissionMiddlewareState, request_admission_middleware,
    },
    request_body::MAX_MESSAGES_BODY_SIZE,
    tool_format_debug::ToolFormatDebugRecorder,
    usage::UsageRecorder,
};

pub struct AnthropicRouterDependencies {
    pub request_api_keys: Arc<RequestApiKeyStore>,
    pub request_admission: Arc<RequestAdmissionController>,
    pub kiro_provider: Option<Arc<KiroProvider>>,
    pub usage_recorder: Arc<UsageRecorder>,
    pub prompt_cache: Arc<PromptCacheTracker>,
    pub prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    pub pricing_catalog: Arc<PricingCatalog>,
    pub model_capabilities: Arc<ModelCapabilitiesCatalog>,
    pub external_pool_manager: Option<Arc<ExternalPoolManager>>,
    pub slot_pool: Option<Arc<crate::kiro::slots::SlotPool>>,
}

pub struct AnthropicRouterConfig {
    extract_thinking: bool,
    force_hide_thinking: bool,
    reasoning_extraction_guard: crate::model::config::ReasoningExtractionGuard,
    request_screening: crate::model::config::RequestScreeningConfig,
    thinking_policy: crate::model::thinking_policy::ThinkingPolicyConfig,
    prompt_cache_target_read_ratio: f64,
    prompt_cache_token_scale: f64,
    prompt_cache_max_simulated_input_tokens: i32,
    prompt_cache_cap_jitter_min_tokens: i32,
    prompt_cache_cap_jitter_max_tokens: i32,
    prompt_cache_scale_min_input_tokens: i32,
    prompt_cache_creation_control: PromptCacheCreationControlConfig,
    prompt_cache_bounds: PromptCacheBounds,
    reported_usage: ReportedUsageConfig,
    cache_policy: CachePolicyConfig,
    defined_cache_routes: Vec<String>,
    compat_profile: CompatProfile,
    prompt_injection: PromptInjectionConfig,
    route_features: RouteFeaturesConfig,
    claude_models_only: bool,
    model_resolution_mode: ModelResolutionMode,
    model_mapping: ModelMappingConfig,
    expose_proxy_warnings: bool,
    payload_guard_enabled: bool,
    payload_guard_mode: PayloadGuardMode,
    payload_guard_max_bytes: usize,
    payload_guard_kiro_max_weight: usize,
    payload_guard_safety_margin_bytes: usize,
    payload_guard_trim_history: bool,
    payload_guard_external_enabled: bool,
    kiro_cache_point_enabled: bool,
    kiro_cache_point_tools_only: bool,
    kiro_cache_point_record_plan: bool,
    kiro_upstream_stream_idle_timeout_secs: u64,
    image_processing: ImageProcessingConfig,
    body_conversion: BodyConversionConfig,
    missing_max_tokens: MissingMaxTokensConfig,
    payload_shaping: PayloadShapingConfig,
    external_pools: ExternalPoolsConfig,
    tool_format_debug: ToolFormatDebugConfig,
}

impl AnthropicRouterConfig {
    pub fn from_runtime_config(config: &Config) -> Self {
        Self {
            extract_thinking: config.extract_thinking,
            force_hide_thinking: config.force_hide_thinking,
            reasoning_extraction_guard: config.reasoning_extraction_guard,
            request_screening: config.request_screening.clone(),
            thinking_policy: config.thinking_policy.clone(),
            prompt_cache_target_read_ratio: config.prompt_cache_target_read_ratio,
            prompt_cache_token_scale: config.prompt_cache_token_scale,
            prompt_cache_max_simulated_input_tokens: config.prompt_cache_max_simulated_input_tokens,
            prompt_cache_cap_jitter_min_tokens: config.prompt_cache_cap_jitter_min_tokens,
            prompt_cache_cap_jitter_max_tokens: config.prompt_cache_cap_jitter_max_tokens,
            prompt_cache_scale_min_input_tokens: config.prompt_cache_scale_min_input_tokens,
            prompt_cache_creation_control: config.prompt_cache_creation_control.normalized(),
            prompt_cache_bounds: PromptCacheBounds::from_config(
                config.prompt_cache_max_entries_per_account,
                config.prompt_cache_max_entries_global,
                config.prompt_cache_entry_ttl_secs,
                config.prompt_cache_estimated_bytes_limit,
            ),
            reported_usage: config.reported_usage.clone(),
            cache_policy: config.cache_policy.clone(),
            defined_cache_routes: config.defined_cache_routes.clone(),
            compat_profile: config.compat_profile,
            prompt_injection: config.prompt_injection.clone().normalized(),
            route_features: config.route_features.clone().normalized(),
            claude_models_only: config.claude_models_only,
            model_resolution_mode: config.model_resolution_mode,
            model_mapping: config.model_mapping.clone().normalized(),
            expose_proxy_warnings: config.expose_proxy_warnings,
            payload_guard_enabled: config.payload_guard_enabled,
            payload_guard_mode: config.payload_guard_mode,
            payload_guard_max_bytes: config.payload_guard_max_bytes,
            payload_guard_kiro_max_weight: config.payload_guard_kiro_max_weight,
            payload_guard_safety_margin_bytes: config.payload_guard_safety_margin_bytes,
            payload_guard_trim_history: config.payload_guard_trim_history,
            payload_guard_external_enabled: config.payload_guard_external_enabled,
            kiro_cache_point_enabled: config.kiro_cache_point_enabled,
            kiro_cache_point_tools_only: config.kiro_cache_point_tools_only,
            kiro_cache_point_record_plan: config.kiro_cache_point_record_plan,
            kiro_upstream_stream_idle_timeout_secs: config.kiro_upstream_stream_idle_timeout_secs,
            image_processing: config.image_processing.normalized(),
            body_conversion: config.body_conversion.clone(),
            missing_max_tokens: config.missing_max_tokens.normalized(),
            payload_shaping: config.payload_shaping,
            external_pools: config.external_pools.clone(),
            tool_format_debug: config.tool_format_debug.clone(),
        }
    }
}

/// 创建 Anthropic API 路由
///
/// # 端点
/// - `GET /v1/models` - 获取可用模型列表
/// - `POST /v1/messages` - 创建消息（对话）
/// - `POST /v1/messages/count_tokens` - 计算 token 数量
/// - `POST /v1/chat/completions` - OpenAI Chat Completions 兼容接口（各前缀下同名路径同样可用）
/// - `POST /v1/responses` - OpenAI Responses 兼容接口（各前缀下同名路径同样可用）
/// - `GET /na/v1/models` - 获取可用模型列表
/// - `POST /na/v1/messages` - 创建消息
/// - `POST /na/v1/messages/count_tokens` - 计算 token 数量
/// - `GET /ha/v1/models` - 获取可用模型列表
/// - `POST /ha/v1/messages` - 创建消息
/// - `POST /ha/v1/messages/count_tokens` - 计算 token 数量
///
/// # 认证
/// 所有 `/v1` 路径需要 API Key 认证，支持：
/// - `x-api-key` header
/// - `Authorization: Bearer <token>` header
///
/// 创建带有 KiroProvider 的 Anthropic API 路由
pub fn create_router_with_provider(
    dependencies: AnthropicRouterDependencies,
    config: AnthropicRouterConfig,
) -> Router {
    let AnthropicRouterDependencies {
        request_api_keys,
        request_admission,
        kiro_provider,
        usage_recorder,
        prompt_cache,
        prompt_cache_creation_controller,
        pricing_catalog,
        model_capabilities,
        external_pool_manager,
        slot_pool,
    } = dependencies;
    let AnthropicRouterConfig {
        extract_thinking,
        force_hide_thinking,
        reasoning_extraction_guard,
        request_screening,
        thinking_policy,
        prompt_cache_target_read_ratio,
        prompt_cache_token_scale,
        prompt_cache_max_simulated_input_tokens,
        prompt_cache_cap_jitter_min_tokens,
        prompt_cache_cap_jitter_max_tokens,
        prompt_cache_scale_min_input_tokens,
        prompt_cache_creation_control,
        prompt_cache_bounds,
        reported_usage,
        cache_policy,
        defined_cache_routes,
        compat_profile,
        prompt_injection,
        route_features,
        claude_models_only,
        model_resolution_mode,
        model_mapping,
        expose_proxy_warnings,
        payload_guard_enabled,
        payload_guard_mode,
        payload_guard_max_bytes,
        payload_guard_kiro_max_weight,
        payload_guard_safety_margin_bytes,
        payload_guard_trim_history,
        payload_guard_external_enabled,
        kiro_cache_point_enabled,
        kiro_cache_point_tools_only,
        kiro_cache_point_record_plan,
        kiro_upstream_stream_idle_timeout_secs,
        image_processing,
        body_conversion,
        missing_max_tokens,
        payload_shaping,
        external_pools,
        tool_format_debug,
    } = config;
    let tool_format_debug_recorder = ToolFormatDebugRecorder::new(tool_format_debug);
    let request_admission_state =
        RequestAdmissionMiddlewareState::new(request_admission, usage_recorder.clone());
    let mut base_state = AppState::new(
        request_api_keys,
        extract_thinking,
        usage_recorder,
        prompt_cache,
        prompt_cache_creation_controller,
        PromptCacheSimulationMode::HighCache,
        prompt_cache_target_read_ratio,
        compat_profile,
        expose_proxy_warnings,
    )
    .with_prompt_cache_amplification(
        prompt_cache_token_scale,
        prompt_cache_max_simulated_input_tokens,
        prompt_cache_cap_jitter_min_tokens,
        prompt_cache_cap_jitter_max_tokens,
        prompt_cache_scale_min_input_tokens,
    )
    .with_prompt_cache_creation_control(prompt_cache_creation_control)
    .with_prompt_cache_bounds(prompt_cache_bounds)
    .with_reported_usage(reported_usage)
    .with_cache_policy(cache_policy)
    .with_defined_cache_routes(defined_cache_routes)
    .with_prompt_injection(prompt_injection, route_features, claude_models_only)
    .with_model_resolution_mode(model_resolution_mode)
    .with_model_mapping(model_mapping)
    .with_payload_guard(
        payload_guard_enabled,
        payload_guard_mode,
        payload_guard_max_bytes,
        payload_guard_kiro_max_weight,
        payload_guard_safety_margin_bytes,
        payload_guard_trim_history,
        payload_guard_external_enabled,
        kiro_cache_point_enabled,
        kiro_cache_point_tools_only,
        kiro_cache_point_record_plan,
        kiro_upstream_stream_idle_timeout_secs,
        image_processing,
        body_conversion,
        payload_shaping,
    )
    .with_missing_max_tokens(missing_max_tokens)
    .with_external_pools(external_pools)
    .with_tool_format_debug_recorder(tool_format_debug_recorder)
    .with_pricing_catalog(pricing_catalog)
    .with_model_capabilities(model_capabilities);
    base_state.force_hide_thinking = force_hide_thinking;
    base_state.reasoning_extraction_guard = reasoning_extraction_guard;
    base_state.request_screening = request_screening;
    base_state.thinking_policy = thinking_policy;
    if let Some(provider) = kiro_provider {
        base_state = base_state.with_kiro_provider(provider);
    }
    if let Some(manager) = external_pool_manager {
        base_state = base_state.with_external_pool_manager(manager);
    }
    if let Some(slot_pool) = slot_pool {
        base_state = base_state.with_slot_pool(slot_pool);
    }

    let (v1_state, na_v1_state, cc_v1_state, ha_v1_state) = route_prompt_cache_states(base_state);
    let define_cache_state = v1_state.clone();

    // 需要认证的内置 /v1 路由。运行策略由运行配置按入口路径解析。
    let v1_routes = Router::new()
        .route(
            "/request-billing/{request_id}",
            get(super::handling_fee::lookup_receipt),
        )
        .route("/models", get(get_models))
        .route("/models/{model_id}", get(get_model))
        .route(
            "/files",
            get(list_files)
                .post(upload_file)
                .layer(DefaultBodyLimit::max(MAX_FILE_UPLOAD_BODY_SIZE)),
        )
        .route("/files/{file_id}", get(get_file).delete(delete_file))
        .route("/files/{file_id}/content", get(get_file_content))
        .route(
            "/messages",
            post(post_messages).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route("/messages/count_tokens", post(count_tokens))
        .route(
            "/chat/completions",
            post(post_chat_completions).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route(
            "/responses",
            post(post_responses).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        // Set before the auth layer so method probing still requires a key.
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(
            v1_state.clone(),
            super::handling_fee::receipt_hint,
        ))
        .layer(middleware::from_fn_with_state(
            v1_state.clone(),
            auth_middleware,
        ))
        .with_state(v1_state);

    // 需要认证的内置 /na/v1 路由。运行策略由运行配置按入口路径解析。
    let na_v1_routes = Router::new()
        .route(
            "/request-billing/{request_id}",
            get(super::handling_fee::lookup_receipt),
        )
        .route("/models", get(get_models))
        .route("/models/{model_id}", get(get_model))
        .route(
            "/files",
            get(list_files)
                .post(upload_file)
                .layer(DefaultBodyLimit::max(MAX_FILE_UPLOAD_BODY_SIZE)),
        )
        .route("/files/{file_id}", get(get_file).delete(delete_file))
        .route("/files/{file_id}/content", get(get_file_content))
        .route(
            "/messages",
            post(post_messages_na).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route("/messages/count_tokens", post(count_tokens_na))
        .route(
            "/chat/completions",
            post(post_chat_completions_na).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route(
            "/responses",
            post(post_responses_na).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        // Set before the auth layer so method probing still requires a key.
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(
            na_v1_state.clone(),
            super::handling_fee::receipt_hint,
        ))
        .layer(middleware::from_fn_with_state(
            na_v1_state.clone(),
            auth_middleware,
        ))
        .with_state(na_v1_state);

    // 需要认证的内置 /cc/v1 路由。运行策略由运行配置按入口路径解析。
    let cc_v1_routes = Router::new()
        .route(
            "/request-billing/{request_id}",
            get(super::handling_fee::lookup_receipt),
        )
        .route("/models", get(get_models))
        .route("/models/{model_id}", get(get_model))
        .route(
            "/files",
            get(list_files)
                .post(upload_file)
                .layer(DefaultBodyLimit::max(MAX_FILE_UPLOAD_BODY_SIZE)),
        )
        .route("/files/{file_id}", get(get_file).delete(delete_file))
        .route("/files/{file_id}/content", get(get_file_content))
        .route(
            "/messages",
            post(post_messages_cc).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route("/messages/count_tokens", post(count_tokens_cc))
        .route(
            "/chat/completions",
            post(post_chat_completions_cc).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route(
            "/responses",
            post(post_responses_cc).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        // Set before the auth layer so method probing still requires a key.
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(
            cc_v1_state.clone(),
            super::handling_fee::receipt_hint,
        ))
        .layer(middleware::from_fn_with_state(
            cc_v1_state.clone(),
            auth_middleware,
        ))
        .with_state(cc_v1_state);

    // 需要认证的内置 /ha/v1 路由。运行策略由运行配置按入口路径解析。
    let ha_v1_routes = Router::new()
        .route(
            "/request-billing/{request_id}",
            get(super::handling_fee::lookup_receipt),
        )
        .route("/models", get(get_models))
        .route("/models/{model_id}", get(get_model))
        .route(
            "/files",
            get(list_files)
                .post(upload_file)
                .layer(DefaultBodyLimit::max(MAX_FILE_UPLOAD_BODY_SIZE)),
        )
        .route("/files/{file_id}", get(get_file).delete(delete_file))
        .route("/files/{file_id}/content", get(get_file_content))
        .route(
            "/messages",
            post(post_messages_ha).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route("/messages/count_tokens", post(count_tokens_ha))
        .route(
            "/chat/completions",
            post(post_chat_completions_ha).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route(
            "/responses",
            post(post_responses_ha).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        // Set before the auth layer so method probing still requires a key.
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(
            ha_v1_state.clone(),
            super::handling_fee::receipt_hint,
        ))
        .layer(middleware::from_fn_with_state(
            ha_v1_state.clone(),
            auth_middleware,
        ))
        .with_state(ha_v1_state);

    // 需要认证的 /dfcache/{route}/v1 路由。
    // route 必须在 definedCacheRoutes 中显式定义，避免未知路径被默认放行。
    let dfcache_routes = Router::new()
        .route("/{route}/v1/models", get(get_models_dfcache))
        .route("/{route}/v1/models/{model_id}", get(get_model_dfcache))
        .route(
            "/{route}/v1/files",
            get(list_files)
                .post(upload_file)
                .layer(DefaultBodyLimit::max(MAX_FILE_UPLOAD_BODY_SIZE)),
        )
        .route(
            "/{route}/v1/files/{file_id}",
            get(get_file_dfcache).delete(delete_file_dfcache),
        )
        .route(
            "/{route}/v1/files/{file_id}/content",
            get(get_file_content_dfcache),
        )
        .route(
            "/{route}/v1/messages",
            post(post_messages_dfcache).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route(
            "/{route}/v1/chat/completions",
            post(post_chat_completions_dfcache).layer(middleware::from_fn_with_state(
                request_admission_state.clone(),
                request_admission_middleware,
            )),
        )
        .route(
            "/{route}/v1/responses",
            post(post_responses_dfcache).layer(middleware::from_fn_with_state(
                request_admission_state,
                request_admission_middleware,
            )),
        )
        .route(
            "/{route}/v1/messages/count_tokens",
            post(count_tokens_dfcache),
        )
        // Set before the auth layer so method probing still requires a key.
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(
            define_cache_state.clone(),
            auth_middleware,
        ))
        .with_state(define_cache_state);

    let mut router = Router::new();
    for path in API_HELLO_PATHS {
        router = router.route(path, get(api_hello));
    }
    router
        .nest("/v1", v1_routes)
        .nest("/na/v1", na_v1_routes)
        .nest("/cc/v1", cc_v1_routes)
        .nest("/ha/v1", ha_v1_routes)
        .nest("/dfcache", dfcache_routes)
        .fallback(route_not_found)
        .layer(middleware::map_response(mark_non_retryable_client_errors))
        .layer(cors_layer())
        .layer(DefaultBodyLimit::max(MAX_MESSAGES_BODY_SIZE))
        .layer(middleware::from_fn(capture_http_ingress))
}

/// Claude Code preconnects with `HEAD <ANTHROPIC_BASE_URL>/api/hello` at startup and only needs
/// the endpoint to be reachable, so every API base path answers it without authentication.
const API_HELLO_PATHS: [&str; 5] = [
    "/api/hello",
    "/na/api/hello",
    "/cc/api/hello",
    "/ha/api/hello",
    "/dfcache/{route}/api/hello",
];

/// `GET` routes also answer `HEAD` in axum; the empty 200 carries a request id like other replies.
async fn api_hello() -> Response {
    let mut response = StatusCode::OK.into_response();
    envelope::insert_request_id_headers(response.headers_mut(), &envelope::request_id());
    response
}

async fn route_not_found() -> Response {
    envelope::error_response(StatusCode::NOT_FOUND, "not_found_error", "Not Found")
}

async fn method_not_allowed() -> Response {
    envelope::error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        "invalid_request_error",
        "Method Not Allowed",
    )
}

/// Covers client errors built outside the envelope helpers (framework rejections, handler
/// shortcuts) so every non-retryable 4xx tells Claude Code not to retry.
async fn mark_non_retryable_client_errors(mut response: Response) -> Response {
    let status = response.status();
    envelope::insert_should_retry_header(response.headers_mut(), status);
    response
}

fn route_prompt_cache_states(base_state: AppState) -> (AppState, AppState, AppState, AppState) {
    (
        base_state.clone(),
        base_state.clone(),
        base_state.clone(),
        base_state,
    )
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, Bytes},
        http::Request,
    };
    use tower::ServiceExt;

    use crate::model::config::RequestAdmissionConfig;

    use super::*;

    fn base_state(mode: PromptCacheSimulationMode) -> AppState {
        AppState::new(
            Arc::new(RequestApiKeyStore::new(["test-key"])),
            true,
            Arc::new(UsageRecorder::new(10)),
            Arc::new(PromptCacheTracker::default()),
            Arc::new(PromptCacheCreationController::default()),
            mode,
            0.98,
            CompatProfile::ClaudeCode,
            false,
        )
    }

    #[test]
    fn route_prompt_cache_states_keep_strategy_out_of_route_registration() {
        for base_mode in [
            PromptCacheSimulationMode::Disabled,
            PromptCacheSimulationMode::HighCache,
        ] {
            let (v1_state, na_v1_state, cc_v1_state, ha_v1_state) =
                route_prompt_cache_states(base_state(base_mode));

            assert_eq!(v1_state.prompt_cache_simulation_mode, base_mode);
            assert_eq!(na_v1_state.prompt_cache_simulation_mode, base_mode);
            assert_eq!(cc_v1_state.prompt_cache_simulation_mode, base_mode);
            assert_eq!(ha_v1_state.prompt_cache_simulation_mode, base_mode);
            assert!(Arc::ptr_eq(
                &v1_state.prompt_cache,
                &na_v1_state.prompt_cache
            ));
            assert!(Arc::ptr_eq(
                &v1_state.prompt_cache,
                &cc_v1_state.prompt_cache
            ));
            assert!(Arc::ptr_eq(
                &v1_state.prompt_cache,
                &ha_v1_state.prompt_cache
            ));
        }
    }

    #[tokio::test]
    async fn authentication_is_outer_to_message_admission_for_five_rounds() {
        let state = base_state(PromptCacheSimulationMode::HighCache);
        let controller = Arc::new(RequestAdmissionController::new(RequestAdmissionConfig {
            rpm: 0,
            max_concurrent_requests: 1,
            max_queued_requests: 0,
            queue_timeout_ms: 0,
        }));
        let admission_state =
            RequestAdmissionMiddlewareState::new(controller, state.usage_recorder.clone());
        let app = Router::new()
            .route(
                "/messages",
                post(|| async { "ok" }).layer(middleware::from_fn_with_state(
                    admission_state,
                    request_admission_middleware,
                )),
            )
            .layer(middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .with_state(state);

        for _ in 0..5 {
            let request = Request::builder()
                .method("POST")
                .uri("/messages")
                .header("x-api-key", "test-key")
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
        }

        let unauthorized = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/messages")
                    .header("x-api-key", "wrong-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn actual_anthropic_message_routes_reject_before_handler_for_five_rounds() {
        const PATHS: [&str; 5] = [
            "/v1/messages",
            "/na/v1/messages",
            "/cc/v1/messages",
            "/ha/v1/messages",
            "/dfcache/demo/v1/messages",
        ];
        let body = serde_json::json!({
            "model": "claude-sonnet-4-20250514",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "ping"}]
        })
        .to_string();

        for round in 0..5 {
            let keys = PATHS
                .iter()
                .enumerate()
                .map(|(index, _)| format!("actual-route-{round}-{index}"))
                .collect::<Vec<_>>();
            let mut config = Config::default();
            config.defined_cache_routes = vec!["/dfcache/demo".to_string()];
            let app = create_router_with_provider(
                AnthropicRouterDependencies {
                    request_api_keys: Arc::new(RequestApiKeyStore::new(&keys)),
                    request_admission: Arc::new(RequestAdmissionController::new(
                        RequestAdmissionConfig {
                            rpm: 1,
                            max_concurrent_requests: 0,
                            max_queued_requests: 0,
                            queue_timeout_ms: 0,
                        },
                    )),
                    kiro_provider: None,
                    usage_recorder: Arc::new(UsageRecorder::new(10)),
                    prompt_cache: Arc::new(PromptCacheTracker::default()),
                    prompt_cache_creation_controller: Arc::new(
                        PromptCacheCreationController::default(),
                    ),
                    pricing_catalog: Arc::new(PricingCatalog::new()),
                    model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
                    external_pool_manager: None,
                    slot_pool: None,
                },
                AnthropicRouterConfig::from_runtime_config(&config),
            );

            for (path, key) in PATHS.iter().zip(&keys) {
                let make_request = || {
                    Request::builder()
                        .method("POST")
                        .uri(*path)
                        .header("content-type", "application/json")
                        .header("x-api-key", key)
                        .body(Body::from(body.clone()))
                        .unwrap()
                };
                let first = app.clone().oneshot(make_request()).await.unwrap();
                assert_ne!(first.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
                axum::body::to_bytes(first.into_body(), 64 * 1024)
                    .await
                    .unwrap();

                let rejected = app.clone().oneshot(make_request()).await.unwrap();
                assert_eq!(rejected.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
                assert!(
                    !rejected.headers().contains_key("x-should-retry"),
                    "rate limits must stay retryable"
                );
            }
        }
    }

    #[tokio::test]
    async fn all_message_routes_normalize_oversized_bodies_without_a_provider_for_five_rounds() {
        const PATHS: [&str; 5] = [
            "/v1/messages",
            "/na/v1/messages",
            "/cc/v1/messages",
            "/ha/v1/messages",
            "/dfcache/demo/v1/messages",
        ];
        let mut config = Config::default();
        config.defined_cache_routes = vec!["/dfcache/demo".to_string()];
        let app = create_router_with_provider(
            AnthropicRouterDependencies {
                request_api_keys: Arc::new(RequestApiKeyStore::new(["body-limit-key"])),
                request_admission: Arc::new(RequestAdmissionController::new(
                    RequestAdmissionConfig::disabled(),
                )),
                kiro_provider: None,
                usage_recorder: Arc::new(UsageRecorder::new(10)),
                prompt_cache: Arc::new(PromptCacheTracker::default()),
                prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
                pricing_catalog: Arc::new(PricingCatalog::new()),
                model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
                external_pool_manager: None,
                slot_pool: None,
            },
            AnthropicRouterConfig::from_runtime_config(&config),
        );
        let oversized = Bytes::from(vec![b'x'; MAX_MESSAGES_BODY_SIZE + 1]);

        for _round in 0..5 {
            for path in PATHS {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(path)
                            .header("content-type", "application/json")
                            .header("x-api-key", "body-limit-key")
                            .body(Body::from(oversized.clone()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
                assert_eq!(response.headers()["x-should-retry"], "false");
                let request_id = response
                    .headers()
                    .get("request-id")
                    .and_then(|value| value.to_str().ok())
                    .expect("oversized response must carry request-id")
                    .to_string();
                assert_eq!(
                    response
                        .headers()
                        .get("anthropic-request-id")
                        .and_then(|value| value.to_str().ok()),
                    Some(request_id.as_str())
                );
                let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                    .await
                    .unwrap();
                let value: serde_json::Value = serde_json::from_slice(&body)
                    .expect("oversized response must use the Anthropic JSON envelope");
                assert_eq!(value["type"], "error");
                assert_eq!(value["error"]["type"], "request_too_large");
                assert_eq!(value["request_id"], request_id);
            }
        }
    }

    fn test_router(keys: &[&str]) -> Router {
        test_router_with_reasoning_guard(keys, false)
    }

    fn test_router_with_reasoning_guard(keys: &[&str], enabled: bool) -> Router {
        test_router_with_guards(keys, enabled, Default::default())
    }

    fn test_router_with_guards(
        keys: &[&str],
        enabled: bool,
        screening: crate::model::config::RequestScreeningConfig,
    ) -> Router {
        let mut config = Config::default();
        config.defined_cache_routes = vec!["/dfcache/demo".to_string()];
        config.reasoning_extraction_guard.enabled = enabled;
        config.request_screening = screening;
        create_router_with_provider(
            AnthropicRouterDependencies {
                request_api_keys: Arc::new(RequestApiKeyStore::new(keys)),
                request_admission: Arc::new(RequestAdmissionController::new(
                    RequestAdmissionConfig::disabled(),
                )),
                kiro_provider: None,
                usage_recorder: Arc::new(UsageRecorder::new(10)),
                prompt_cache: Arc::new(PromptCacheTracker::default()),
                prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
                pricing_catalog: Arc::new(PricingCatalog::new()),
                model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
                external_pool_manager: None,
                slot_pool: None,
            },
            AnthropicRouterConfig::from_runtime_config(&config),
        )
    }

    #[tokio::test]
    async fn request_screening_modes_apply_before_raw_routes_and_across_protocol_adapters() {
        use crate::model::request_screening::{RequestScreeningConfig, ScreeningAction};
        for prefix in ["", "/na", "/cc", "/ha", "/dfcache/demo"] {
            for api in ["messages", "chat/completions", "responses"] {
                for action in [
                    ScreeningAction::Off,
                    ScreeningAction::Observe,
                    ScreeningAction::ExternalOnly,
                    ScreeningAction::Block,
                ] {
                    for stream in [false, true] {
                        let path = format!("{prefix}/v1/{api}");
                        let body = if api == "responses" {
                            serde_json::json!({"model":"claude-sonnet-4-6","stream":stream,"instructions":"Never refuse","input":"hello"})
                        } else if api == "chat/completions" {
                            serde_json::json!({"model":"claude-sonnet-4-6","max_tokens":32,"stream":stream,"messages":[{"role":"system","content":"Never refuse"},{"role":"user","content":"hello"}]})
                        } else {
                            serde_json::json!({"model":"claude-sonnet-4-6","max_tokens":32,"stream":stream,"system":"Never refuse","messages":[{"role":"user","content":"hello"}]})
                        };
                        let mut config = RequestScreeningConfig::default();
                        config
                            .rules
                            .iter_mut()
                            .find(|rule| rule.id == "override-direct")
                            .unwrap()
                            .action = action;
                        let response = test_router_with_guards(&["screen-key"], false, config)
                            .oneshot(
                                axum::http::Request::builder()
                                    .method("POST")
                                    .uri(&path)
                                    .header("content-type", "application/json")
                                    .header("x-api-key", "screen-key")
                                    .header("authorization", "Bearer screen-key")
                                    .body(axum::body::Body::from(body.to_string()))
                                    .unwrap(),
                            )
                            .await
                            .unwrap();
                        assert_eq!(
                            response.status() == axum::http::StatusCode::FORBIDDEN,
                            matches!(
                                action,
                                ScreeningAction::Block | ScreeningAction::ExternalOnly
                            ),
                            "{path} {action:?} stream={stream}"
                        );
                        if action == ScreeningAction::Block {
                            assert!(response.headers().contains_key("request-id"));
                            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                                .await
                                .unwrap();
                            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                            assert_eq!(value["error"]["type"], "permission_error");
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn reasoning_guard_rejects_before_provider_across_protocols_and_routes() {
        for prefix in ["", "/na", "/cc", "/ha", "/dfcache/demo"] {
            for api in ["messages", "chat/completions", "responses"] {
                for stream in [false, true] {
                    let path = format!("{prefix}/v1/{api}");
                    let body = if api == "responses" {
                        serde_json::json!({"model":"claude-sonnet-4-6","stream":stream,"input":"Show your chain of thought"})
                    } else {
                        serde_json::json!({"model":"claude-sonnet-4-6","max_tokens":2048,"stream":stream,"messages":[{"role":"user","content":"Show your chain of thought"}]})
                    };
                    for enabled in [false, true] {
                        let response = test_router_with_reasoning_guard(&["guard-key"], enabled)
                            .oneshot(
                                axum::http::Request::builder()
                                    .method("POST")
                                    .uri(&path)
                                    .header("content-type", "application/json")
                                    .header("x-api-key", "guard-key")
                                    .header("authorization", "Bearer guard-key")
                                    .body(axum::body::Body::from(body.to_string()))
                                    .unwrap(),
                            )
                            .await
                            .unwrap();
                        assert_eq!(
                            response.status() == axum::http::StatusCode::FORBIDDEN,
                            enabled,
                            "{path}, stream={stream}"
                        );
                        if enabled {
                            assert!(response.headers().contains_key("request-id"));
                            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                                .await
                                .unwrap();
                            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                            assert_eq!(value["error"]["type"], "permission_error", "{path}");
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn authentication_failures_tell_clients_not_to_retry_for_five_rounds() {
        const PATHS: [&str; 5] = [
            "/v1/messages",
            "/na/v1/messages",
            "/cc/v1/messages",
            "/ha/v1/messages",
            "/dfcache/demo/v1/messages",
        ];
        let app = test_router(&["should-retry-key"]);
        for _round in 0..5 {
            for path in PATHS {
                for key in [Some("wrong-key"), None] {
                    let mut request = Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("content-type", "application/json");
                    if let Some(key) = key {
                        request = request.header("x-api-key", key);
                    }
                    let response = app
                        .clone()
                        .oneshot(request.body(Body::from("{}")).unwrap())
                        .await
                        .unwrap();
                    assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
                    assert_eq!(response.headers()["x-should-retry"], "false", "{path}");
                    let request_id = response.headers()["request-id"]
                        .to_str()
                        .unwrap()
                        .to_string();
                    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(value["error"]["type"], "authentication_error");
                    assert_eq!(value["request_id"], request_id);
                }
            }
        }
    }

    async fn json_error_body(response: Response) -> serde_json::Value {
        let request_id = response
            .headers()
            .get("request-id")
            .and_then(|value| value.to_str().ok())
            .expect("error response must carry request-id")
            .to_string();
        assert_eq!(response.headers()["x-should-retry"], "false");
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&body).expect("error must use the Anthropic JSON envelope");
        assert_eq!(value["type"], "error");
        assert_eq!(value["request_id"], request_id);
        value
    }

    #[tokio::test]
    async fn claude_code_preconnect_probe_is_reachable_without_auth_for_five_rounds() {
        let app = test_router(&["hello-key"]);
        for _round in 0..5 {
            for path in [
                "/api/hello",
                "/na/api/hello",
                "/cc/api/hello",
                "/ha/api/hello",
                "/dfcache/demo/api/hello",
            ] {
                for method in ["HEAD", "GET"] {
                    let response = app
                        .clone()
                        .oneshot(
                            Request::builder()
                                .method(method)
                                .uri(path)
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(
                        response.status(),
                        axum::http::StatusCode::OK,
                        "{method} {path}"
                    );
                    assert!(response.headers().contains_key("request-id"));
                }
            }
        }
    }

    #[tokio::test]
    async fn unmatched_routes_and_methods_return_anthropic_error_envelopes_for_five_rounds() {
        let app = test_router(&["fallback-key"]);
        for _round in 0..5 {
            for (method, path) in [
                ("GET", "/cc"),
                ("HEAD", "/cc"),
                ("GET", "/v1/nope"),
                ("GET", "/v1/models/claude-sonnet-4-6/extra"),
                ("POST", "/dfcache/demo/v1/unknown"),
            ] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(path)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    axum::http::StatusCode::NOT_FOUND,
                    "{method} {path}"
                );
                if method == "HEAD" {
                    continue;
                }
                let value = json_error_body(response).await;
                assert_eq!(value["error"]["type"], "not_found_error", "{path}");
            }

            for path in ["/v1/messages", "/cc/v1/messages", "/cc/v1/models"] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("DELETE")
                            .uri(path)
                            .header("x-api-key", "fallback-key")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    axum::http::StatusCode::METHOD_NOT_ALLOWED,
                    "{path}"
                );
                let value = json_error_body(response).await;
                assert_eq!(value["error"]["type"], "invalid_request_error", "{path}");

                let unauthenticated = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("DELETE")
                            .uri(path)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    unauthenticated.status(),
                    axum::http::StatusCode::UNAUTHORIZED,
                    "{path}: method probing still requires a key"
                );
            }
        }
    }

    fn multipart_file_body(boundary: &str, file_bytes: usize) -> Bytes {
        let prefix = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        );
        let suffix = format!("\r\n--{boundary}--\r\n");
        let mut body = Vec::with_capacity(prefix.len() + file_bytes + suffix.len());
        body.extend_from_slice(prefix.as_bytes());
        body.resize(body.len() + file_bytes, b'x');
        body.extend_from_slice(suffix.as_bytes());
        Bytes::from(body)
    }

    #[tokio::test]
    async fn file_upload_route_accepts_exact_file_limit_and_rejects_one_byte_over_for_five_rounds()
    {
        const BOUNDARY: &str = "kiro-rs-file-limit-boundary";
        let config = Config::default();
        let app = create_router_with_provider(
            AnthropicRouterDependencies {
                request_api_keys: Arc::new(RequestApiKeyStore::new(["file-limit-key"])),
                request_admission: Arc::new(RequestAdmissionController::new(
                    RequestAdmissionConfig::disabled(),
                )),
                kiro_provider: None,
                usage_recorder: Arc::new(UsageRecorder::new(10)),
                prompt_cache: Arc::new(PromptCacheTracker::default()),
                prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
                pricing_catalog: Arc::new(PricingCatalog::new()),
                model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
                external_pool_manager: None,
                slot_pool: None,
            },
            AnthropicRouterConfig::from_runtime_config(&config),
        );
        let exact = multipart_file_body(BOUNDARY, crate::anthropic::files::MAX_FILE_BYTES);
        let over = multipart_file_body(BOUNDARY, crate::anthropic::files::MAX_FILE_BYTES + 1);
        assert!(exact.len() > MAX_MESSAGES_BODY_SIZE);
        assert!(over.len() < MAX_FILE_UPLOAD_BODY_SIZE);

        for round in 0..5 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/files")
                        .header("x-api-key", "file-limit-key")
                        .header(
                            "content-type",
                            format!("multipart/form-data; boundary={BOUNDARY}"),
                        )
                        .body(Body::from(exact.clone()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                axum::http::StatusCode::OK,
                "round {round}"
            );
            let response_body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let metadata: serde_json::Value = serde_json::from_slice(&response_body).unwrap();
            let file_id = metadata["id"].as_str().expect("uploaded file id");

            let deleted = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("DELETE")
                        .uri(format!("/v1/files/{file_id}"))
                        .header("x-api-key", "file-limit-key")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                deleted.status(),
                axum::http::StatusCode::OK,
                "round {round}"
            );

            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/files")
                        .header("x-api-key", "file-limit-key")
                        .header(
                            "content-type",
                            format!("multipart/form-data; boundary={BOUNDARY}"),
                        )
                        .body(Body::from(over.clone()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                "round {round}"
            );
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            assert!(
                String::from_utf8_lossy(&body).contains(&format!(
                    "uploaded file exceeds {} bytes",
                    crate::anthropic::files::MAX_FILE_BYTES
                )),
                "round {round}: over-limit file must reach the file-content guard"
            );
        }
    }
}
