//! Admin API 路由配置

use axum::{
    Router, middleware,
    routing::{delete, get, patch, post, put},
};
use tower_http::compression::{
    CompressionLayer,
    predicate::{And, DefaultPredicate, NotForContentType, Predicate},
};

use super::handlers::{get_model_access_diagnostics, run_model_access_diagnostics};
use super::{
    capture_handlers::{download_capture, get_capture_overview, start_capture, stop_capture},
    handlers::{
        add_credential, apply_kiro_client_version, apply_score_profile, batch_create_kiro_api_keys,
        batch_delete_credentials, batch_import_credentials, batch_update_credentials,
        cancel_usage_cleanup, check_kiro_client_version, clear_credential_in_flight,
        clear_external_pool_auto_disabled, clear_external_pool_cooldown, clear_usage_records,
        create_external_pool, create_kiro_api_key, create_proxy_resource, create_request_api_key,
        delete_credential, delete_disabled_credentials, delete_external_pool, delete_kiro_api_key,
        delete_manual_model, delete_manual_model_price, delete_proxy_resource,
        delete_request_api_key, discover_credential_supported_models,
        discover_external_pool_supported_models,
        discover_external_pool_supported_models_from_request, export_credentials,
        force_refresh_token, get_access_keys, get_account_event_summary, get_all_credentials,
        get_audit_logs, get_credential_balance, get_credential_credit_summary,
        get_credential_diagnostics, get_credential_info, get_credential_profile_snapshot,
        get_credentials_account_info, get_credentials_facets, get_credentials_list,
        get_credentials_page, get_credentials_runtime, get_credentials_summary,
        get_credentials_usage_summary, get_external_pool_status, get_external_pools,
        get_forced_model_catalog, get_load_balancing_mode, get_model_capabilities,
        get_model_pricing, get_prompt_injection_catalog, get_proxy_resources,
        get_request_key_usage_limits, get_runtime_config, get_score_profile,
        get_subscription_model_lists, get_system_version, get_usage_cleanup_status,
        get_usage_dashboard, get_usage_dashboard_accounts, get_usage_dashboard_breakdown,
        get_usage_dashboard_external_pool_billing, get_usage_dashboard_external_pool_risk,
        get_usage_dashboard_overview, get_usage_dashboard_overview_external,
        get_usage_dashboard_overview_local, get_usage_dashboard_overview_rankings,
        get_usage_dashboard_overview_series, get_usage_dashboard_overview_summary,
        get_usage_dashboard_series, get_usage_dashboard_top, get_usage_dashboard_windows,
        get_usage_records, get_usage_records_page, get_usage_summary, get_usage_writer_stats,
        import_proxy_resources, list_kiro_api_keys, pin_kiro_client_version,
        preview_prompt_injection, preview_request_screening, preview_usage_cleanup,
        refresh_credentials_info, reset_failure_count, reset_request_key_usage,
        restore_score_profile, resume_usage_cleanup, rollback_kiro_client_version,
        save_kiro_api_key, set_credential_concurrency, set_credential_disabled,
        set_credential_fast, set_credential_overage, set_credential_priority, set_credential_proxy,
        set_credential_rate_limit_auto_disable, set_credential_regions,
        set_credential_route_policy, set_credential_rpm, set_credential_supported_models,
        set_credential_vm_enabled, set_credential_warmup, set_external_pool_enabled,
        set_external_pool_supported_models, set_load_balancing_mode, set_subscription_model_list,
        start_usage_cleanup, sync_credential_supported_models, sync_credentials_profile_arn,
        sync_external_pool_supported_models, sync_model_capabilities, sync_model_pricing,
        sync_subscription_model_list, test_all_proxy_resources, test_credential,
        test_external_pool, test_proxy_resource, test_proxy_resource_config, update_admin_api_key,
        update_credential_auth, update_external_pool, update_proxy_resource,
        update_request_api_key, update_runtime_config, upsert_manual_model,
        upsert_manual_model_price,
    },
    inventory::http as inventory_http,
    middleware::{AdminState, admin_auth_middleware},
    public_pool::{get_public_pool_config, set_public_pool_config},
    route_scenarios::http as route_scenario_http,
    slots as slots_http,
};

/// 创建 Admin API 路由
///
/// # 端点
/// - `GET /credentials` - 获取所有凭据状态
/// - `GET /credentials-paged` - 分页获取凭据状态
/// - `POST /credentials` - 添加新凭据
/// - `DELETE /credentials/:id` - 删除凭据
/// - `POST /credentials/batch-delete` - 按 ID 批量删除凭据
/// - `POST /credentials/:id/disabled` - 设置凭据禁用状态
/// - `POST /credentials/:id/priority` - 设置凭据优先级
/// - `POST /credentials/:id/reset` - 重置失败计数
/// - `POST /credentials/:id/refresh` - 强制刷新 Token
/// - `GET /credentials/:id/info` - 查询凭据账号信息
/// - `GET /credentials/:id/balance` - 获取凭据账号信息（兼容旧路径）
/// - `POST /credentials/:id/test` - 测试指定凭据的模型调用
/// - `GET /config/load-balancing` - 获取负载均衡模式
/// - `PUT /config/load-balancing` - 设置负载均衡模式
///
/// # 认证
/// 需要 Admin API Key 认证，支持：
/// - `x-api-key` header
/// - `Authorization: Bearer <token>` header
pub fn create_admin_router(state: AdminState) -> Router {
    Router::new()
        .route(
            "/credentials",
            get(get_all_credentials).post(add_credential),
        )
        .route("/credentials/import", post(batch_import_credentials))
        .route("/credentials/kiro-api-key", post(create_kiro_api_key))
        .route("/credentials/kiro-api-keys/list", post(list_kiro_api_keys))
        .route("/credentials/kiro-api-keys/save", post(save_kiro_api_key))
        .route(
            "/credentials/kiro-api-keys/delete",
            post(delete_kiro_api_key),
        )
        .route(
            "/credentials/kiro-api-keys/batch",
            post(batch_create_kiro_api_keys),
        )
        .route("/inventory", get(inventory_http::list))
        .route("/inventory/ids", get(inventory_http::ids))
        .route("/inventory/import", post(inventory_http::import))
        .route("/inventory/check", post(inventory_http::check))
        .route("/inventory/proxy", post(inventory_http::proxy))
        .route("/inventory/push", post(inventory_http::push))
        .route("/inventory/delete", post(inventory_http::delete))
        .route("/inventory/groups", get(inventory_http::groups))
        .route("/inventory/group", post(inventory_http::set_group))
        .route(
            "/inventory/groups/rename",
            post(inventory_http::rename_group),
        )
        .route(
            "/inventory/groups/delete",
            post(inventory_http::delete_group),
        )
        .route("/inventory/export", get(inventory_http::export))
        .route(
            "/credentials/move-to-inventory/preview",
            post(inventory_http::move_preview),
        )
        .route(
            "/credentials/move-to-inventory",
            post(inventory_http::move_from_pool),
        )
        .route("/inventory/{id}", put(inventory_http::update))
        .route("/inventory/{id}/test", post(inventory_http::test))
        .route(
            "/route-scenarios",
            get(route_scenario_http::list).post(route_scenario_http::create),
        )
        .route(
            "/route-scenarios/options",
            get(route_scenario_http::options),
        )
        .route(
            "/route-scenarios/current",
            get(route_scenario_http::current),
        )
        .route(
            "/route-scenarios/{id}",
            put(route_scenario_http::update).delete(route_scenario_http::delete),
        )
        .route(
            "/route-scenarios/{id}/preview",
            get(route_scenario_http::preview),
        )
        .route(
            "/route-scenarios/{id}/apply",
            post(route_scenario_http::apply),
        )
        .route("/credentials/batch-update", post(batch_update_credentials))
        .route("/credentials/batch-delete", post(batch_delete_credentials))
        .route("/credentials/export", get(export_credentials))
        .route(
            "/credentials/credit-summary",
            get(get_credential_credit_summary),
        )
        .route("/credentials/summary", get(get_credentials_summary))
        .route("/credentials/facets", get(get_credentials_facets))
        .route("/credentials/runtime", get(get_credentials_runtime))
        .route(
            "/credentials/{id}/diagnostics",
            get(get_credential_diagnostics),
        )
        .route(
            "/credentials/{id}/profile-snapshot",
            get(get_credential_profile_snapshot),
        )
        .route(
            "/credentials/{id}/model-diagnostics",
            get(get_model_access_diagnostics).post(run_model_access_diagnostics),
        )
        .route(
            "/credentials/account-info",
            get(get_credentials_account_info),
        )
        .route(
            "/credentials/usage-summary",
            get(get_credentials_usage_summary),
        )
        .route("/credentials/list", get(get_credentials_list))
        .route("/credentials-list", get(get_credentials_list))
        .route("/credentials/disabled", delete(delete_disabled_credentials))
        .route("/credentials-paged", get(get_credentials_page))
        .route("/credentials/{id}", delete(delete_credential))
        .route("/credentials/{id}/auth", patch(update_credential_auth))
        .route("/credentials/{id}/disabled", post(set_credential_disabled))
        .route("/credentials/{id}/priority", post(set_credential_priority))
        .route("/credentials/{id}/fast", post(set_credential_fast))
        .route(
            "/credentials/{id}/route-policy",
            post(set_credential_route_policy),
        )
        .route(
            "/credentials/{id}/vm-enabled",
            post(set_credential_vm_enabled),
        )
        .route(
            "/credentials/{id}/concurrency",
            post(set_credential_concurrency),
        )
        .route("/credentials/{id}/rpm", post(set_credential_rpm))
        .route(
            "/credentials/{id}/rate-limit-auto-disable",
            post(set_credential_rate_limit_auto_disable),
        )
        .route(
            "/credentials/{id}/supported-models",
            post(set_credential_supported_models),
        )
        .route(
            "/credentials/{id}/supported-models/sync",
            post(sync_credential_supported_models),
        )
        .route(
            "/credentials/{id}/supported-models/discover",
            post(discover_credential_supported_models),
        )
        .route("/credentials/{id}/regions", post(set_credential_regions))
        .route("/credentials/{id}/warmup", post(set_credential_warmup))
        .route(
            "/credentials/{id}/in-flight/clear",
            post(clear_credential_in_flight),
        )
        .route("/credentials/{id}/reset", post(reset_failure_count))
        .route("/credentials/{id}/refresh", post(force_refresh_token))
        .route("/credentials/{id}/balance", get(get_credential_balance))
        .route("/credentials/{id}/info", get(get_credential_info))
        .route("/credentials/{id}/overage", post(set_credential_overage))
        .route("/credentials/info/refresh", post(refresh_credentials_info))
        .route(
            "/credentials/profile-arn/sync",
            post(sync_credentials_profile_arn),
        )
        .route("/credentials/{id}/test", post(test_credential))
        .route("/credentials/{id}/proxy", post(set_credential_proxy))
        .route(
            "/proxy-resources",
            get(get_proxy_resources).post(create_proxy_resource),
        )
        .route("/proxy-resources/import", post(import_proxy_resources))
        .route("/proxy-resources/test", post(test_proxy_resource_config))
        .route("/proxy-resources/test-all", post(test_all_proxy_resources))
        .route("/proxy-resources/{id}/test", post(test_proxy_resource))
        .route(
            "/proxy-resources/{id}",
            put(update_proxy_resource).delete(delete_proxy_resource),
        )
        .route(
            "/external-pools",
            get(get_external_pools).post(create_external_pool),
        )
        .route("/external-pools/status", get(get_external_pool_status))
        .route(
            "/external-pools/supported-models/discover",
            post(discover_external_pool_supported_models_from_request),
        )
        .route(
            "/external-pools/{id}",
            put(update_external_pool).delete(delete_external_pool),
        )
        .route(
            "/external-pools/{id}/enabled",
            post(set_external_pool_enabled),
        )
        .route(
            "/external-pools/{id}/copy",
            post(super::handlers::copy_external_pool),
        )
        .route(
            "/external-pools/{id}/supported-models",
            post(set_external_pool_supported_models),
        )
        .route(
            "/external-pools/{id}/supported-models/sync",
            post(sync_external_pool_supported_models),
        )
        .route(
            "/external-pools/{id}/supported-models/discover",
            post(discover_external_pool_supported_models),
        )
        .route(
            "/external-pools/{id}/auto-disabled/clear",
            post(clear_external_pool_auto_disabled),
        )
        .route(
            "/external-pools/{id}/cooldown/clear",
            post(clear_external_pool_cooldown),
        )
        .route("/external-pools/{id}/test", post(test_external_pool))
        .route("/slots", get(slots_http::list_slots))
        .route("/slots/summary", get(slots_http::slots_summary))
        .route("/slots/reconcile", post(slots_http::reconcile_slots))
        .route(
            "/slots/provision-missing",
            post(slots_http::provision_missing_slots),
        )
        .route(
            "/slots/{id}",
            get(slots_http::get_slot_detail).delete(slots_http::destroy_slot),
        )
        .route("/slots/{id}/start", post(slots_http::start_slot))
        .route("/slots/{id}/stop", post(slots_http::stop_slot))
        .route("/slots/{id}/recreate", post(slots_http::recreate_slot))
        .route(
            "/slots/{id}/health-check",
            post(slots_http::health_check_slot),
        )
        .route("/slots/{id}/events", get(slots_http::slot_events))
        .route("/slots/{id}/logs", get(slots_http::slot_logs))
        .route("/slots/{id}/mint-key", post(slots_http::mint_slot_key))
        .route("/slots/{id}/rotate-key", post(slots_http::rotate_slot_key))
        .route("/slots/{id}/push-auth", post(slots_http::push_slot_auth))
        .route("/usage-records", get(get_usage_records))
        .route("/usage-records-paged", get(get_usage_records_page))
        .route("/usage-records/clear", post(clear_usage_records))
        .route(
            "/usage-records/cleanup/preview",
            post(preview_usage_cleanup),
        )
        .route("/usage-records/cleanup/start", post(start_usage_cleanup))
        .route("/usage-records/cleanup/resume", post(resume_usage_cleanup))
        .route(
            "/usage-records/cleanup/status",
            get(get_usage_cleanup_status),
        )
        .route("/usage-records/cleanup/cancel", post(cancel_usage_cleanup))
        .route("/usage-summary", get(get_usage_summary))
        .route("/usage-dashboard", get(get_usage_dashboard))
        .route(
            "/usage-dashboard/overview",
            get(get_usage_dashboard_overview),
        )
        .route(
            "/usage-dashboard/overview/summary",
            get(get_usage_dashboard_overview_summary),
        )
        .route(
            "/usage-dashboard/overview/series",
            get(get_usage_dashboard_overview_series),
        )
        .route(
            "/usage-dashboard/overview/local",
            get(get_usage_dashboard_overview_local),
        )
        .route(
            "/usage-dashboard/overview/external",
            get(get_usage_dashboard_overview_external),
        )
        .route(
            "/usage-dashboard/overview/rankings",
            get(get_usage_dashboard_overview_rankings),
        )
        .route("/usage-dashboard/windows", get(get_usage_dashboard_windows))
        .route("/usage-dashboard/series", get(get_usage_dashboard_series))
        .route("/usage-dashboard/top", get(get_usage_dashboard_top))
        .route(
            "/usage-dashboard/accounts",
            get(get_usage_dashboard_accounts),
        )
        .route(
            "/usage-dashboard/breakdown",
            get(get_usage_dashboard_breakdown),
        )
        .route(
            "/usage-dashboard/external-pool-billing",
            get(get_usage_dashboard_external_pool_billing),
        )
        .route(
            "/usage-dashboard/external-pool-risk",
            get(get_usage_dashboard_external_pool_risk),
        )
        .route("/usage-writer-stats", get(get_usage_writer_stats))
        .route("/audit-logs", get(get_audit_logs))
        .route(
            "/audit-logs/account-summary",
            get(get_account_event_summary),
        )
        .route(
            "/config/load-balancing",
            get(get_load_balancing_mode).put(set_load_balancing_mode),
        )
        .route(
            "/config/runtime",
            get(get_runtime_config).put(update_runtime_config),
        )
        .route(
            "/config/request-screening",
            patch(super::screening_handlers::update_settings)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/config/request-screening/preview",
            post(preview_request_screening).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/screening/incidents", get(super::screening_handlers::list))
        .route(
            "/screening/incidents/search",
            post(super::screening_handlers::search),
        )
        .route(
            "/screening/incidents/{id}",
            get(super::screening_handlers::detail),
        )
        .route(
            "/screening/incidents/{id}/rule",
            post(super::screening_handlers::change_rule),
        )
        .route(
            "/screening/incidents/{id}/review",
            post(super::screening_handlers::review),
        )
        .route(
            "/screening/incidents/{id}/release",
            post(super::screening_handlers::release),
        )
        .route(
            "/config/kiro-version/check",
            post(check_kiro_client_version),
        )
        .route(
            "/config/kiro-version/apply",
            post(apply_kiro_client_version),
        )
        .route("/config/kiro-version/pin", post(pin_kiro_client_version))
        .route(
            "/config/kiro-version/rollback",
            post(rollback_kiro_client_version),
        )
        .route(
            "/prompt-injection/catalog",
            get(get_prompt_injection_catalog),
        )
        .route("/prompt-injection/preview", post(preview_prompt_injection))
        .route(
            "/subscription-model-lists",
            get(get_subscription_model_lists),
        )
        .route(
            "/subscription-model-lists/{tier}",
            put(set_subscription_model_list),
        )
        .route(
            "/subscription-model-lists/{tier}/sync",
            post(sync_subscription_model_list),
        )
        .route("/system/version", get(get_system_version))
        .route("/score-profile", get(get_score_profile))
        .route("/score-profile/apply", post(apply_score_profile))
        .route("/score-profile/restore", post(restore_score_profile))
        .route(
            "/public-pool",
            get(get_public_pool_config).put(set_public_pool_config),
        )
        .route("/diagnostics/capture", get(get_capture_overview))
        .route("/diagnostics/capture/start", post(start_capture))
        .route("/diagnostics/capture/stop", post(stop_capture))
        .route("/diagnostics/capture/{id}/download", get(download_capture))
        .route("/security/keys", get(get_access_keys))
        .route("/security/admin-key", put(update_admin_api_key))
        .route("/security/request-keys", post(create_request_api_key))
        .route(
            "/security/request-keys/usage-limits",
            get(get_request_key_usage_limits),
        )
        .route(
            "/security/request-keys/{id}/usage-limits/reset",
            post(reset_request_key_usage),
        )
        .route(
            "/security/request-keys/{id}",
            put(update_request_api_key).delete(delete_request_api_key),
        )
        .route("/model-pricing", get(get_model_pricing))
        .route("/model-pricing/sync", post(sync_model_pricing))
        .route("/model-pricing/manual", post(upsert_manual_model_price))
        .route(
            "/model-pricing/manual/{model}",
            delete(delete_manual_model_price),
        )
        .route("/model-capabilities", get(get_model_capabilities))
        .route(
            "/forced-model-mapping/catalog",
            get(get_forced_model_catalog),
        )
        .route(
            "/forced-model-mapping/targets",
            get(super::handlers::get_forced_model_targets),
        )
        .route(
            "/forced-model-mapping/knowledge",
            get(super::handlers::get_forced_model_knowledge),
        )
        .route(
            "/model-capabilities/{model}/listed",
            patch(super::handlers::set_model_listed),
        )
        .route("/model-capabilities/sync", post(sync_model_capabilities))
        .route("/model-capabilities/manual", post(upsert_manual_model))
        .route(
            "/model-capabilities/manual/{model}",
            delete(delete_manual_model),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            admin_auth_middleware,
        ))
        .layer(admin_compression_layer())
        .with_state(state)
}

/// Account, proxy and usage lists are large, repetitive JSON; gzip cuts what a slow link has to
/// carry by most of it. Applied only when the client sends `Accept-Encoding: gzip`; capture
/// downloads are already zip archives and pass through as they are.
fn admin_compression_layer()
-> CompressionLayer<And<And<DefaultPredicate, NotForContentType>, NotForContentType>> {
    CompressionLayer::new()
        .gzip(true)
        .no_br()
        .no_deflate()
        .no_zstd()
        .compress_when(
            DefaultPredicate::new()
                .and(NotForContentType::const_new("application/zip"))
                .and(NotForContentType::const_new("application/x-ndjson")),
        )
}

#[cfg(test)]
mod tests {
    use super::admin_compression_layer;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, header},
        response::IntoResponse,
        routing::get,
    };
    use std::io::Read;
    use tower::ServiceExt;

    fn app() -> Router {
        let json = "{\"id\":1,\"email\":\"user@example.com\"}".repeat(200);
        Router::new()
            .route(
                "/json",
                get(move || async move {
                    ([(header::CONTENT_TYPE, "application/json")], json).into_response()
                }),
            )
            .route(
                "/zip",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/zip")],
                        vec![b'z'; 4096],
                    )
                        .into_response()
                }),
            )
            .route(
                "/progress",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/x-ndjson")],
                        "{\"type\":\"progress\"}\n".repeat(200),
                    )
                        .into_response()
                }),
            )
            .layer(admin_compression_layer())
    }

    async fn get_with(path: &str, accept: Option<&str>) -> axum::response::Response {
        let mut request = Request::builder().uri(path);
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT_ENCODING, accept);
        }
        app()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn json_is_gzipped_when_the_client_accepts_it() {
        let response = get_with("/json", Some("gzip, deflate, br")).await;
        assert_eq!(
            response.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        let compressed = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let mut plain = String::new();
        flate2::read::GzDecoder::new(&compressed[..])
            .read_to_string(&mut plain)
            .unwrap();
        assert!(plain.starts_with("{\"id\":1"));
        assert!(
            compressed.len() * 5 < plain.len(),
            "repetitive JSON should shrink well"
        );
    }

    #[tokio::test]
    async fn responses_stay_plain_without_accept_encoding() {
        let response = get_with("/json", None).await;
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
    }

    #[tokio::test]
    async fn progress_is_not_buffered_by_compression() {
        let response = get_with("/progress", Some("gzip")).await;
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
    }

    #[tokio::test]
    async fn zip_downloads_are_not_compressed_again() {
        let response = get_with("/zip", Some("gzip")).await;
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .len(),
            4096
        );
    }
}
