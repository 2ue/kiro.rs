use super::*;
use crate::common::contracts::platform::Platform;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

async fn setup() -> Option<(
    AdminService,
    Arc<PostgresStore>,
    Arc<crate::storage::redis::RedisStore>,
)> {
    let postgres_url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let redis_url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL")?;
    let mut config = Config::default();
    config.postgres.url = Some(postgres_url);
    config.redis.url = Some(redis_url);
    config.redis.key_prefix = format!(
        "claude_pool:test:admin_platform_g5:{}",
        uuid::Uuid::new_v4()
    );
    config.accounts.enabled = true;
    config.accounts.global_max_concurrent_requests = 17;
    config.accounts.max_queued_requests = 23;
    config.accounts.platforms.insert(
        Platform::Gemini,
        crate::config::PlatformCapacityOverride {
            global_max_concurrent_requests: Some(5),
            max_queued_requests: Some(7),
        },
    );
    let postgres = Arc::new(PostgresStore::connect_test(&config).await.unwrap());
    let redis = Arc::new(
        crate::storage::redis::RedisStore::connect(&config)
            .await
            .unwrap(),
    );
    let service = AdminService::new(AdminServiceDependencies {
        runtime: crate::config::runtime::RuntimeConfigStore::new(config, None),
        usage_recorder: Arc::new(UsageRecorder::new(16)),
        pricing_catalog: Arc::new(PricingCatalog::new()),
        model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
        postgres_store: postgres.clone(),
        observability_redis_store: None,
        request_api_key_store: Arc::new(RequestApiKeyStore::new(["g5-request-key"])),
        request_admission: Arc::new(RequestAdmissionController::new(
            crate::config::RequestAdmissionConfig::disabled(),
        )),
        account_manager: Arc::new(DispatchManager::new(postgres.clone(), redis.clone())),
    });
    Some((service, postgres, redis))
}

fn create(service: &AdminService, platform: Platform, name: &str) -> Account {
    service.create_account(serde_json::from_value(json!({
        "platform":platform,"name":name,"baseUrl":"https://upstream.invalid","apiKey":"synthetic-upstream-key",
        "supportedModels":[" models/Date.1-thinking ", "DATE.1-thinking"], "preOutputStreamRetryMode":"early_commit"
    })).unwrap()).unwrap()
}

async fn request(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("x-api-key", "g5-admin-key-12345678")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accounts_http_platform_filter_capacity_copy_and_supported_models_are_isolated() {
    let Some((service, postgres, redis)) = setup().await else {
        return;
    };
    let claude = create(&service, Platform::Claude, "g5-claude");
    let gemini = create(&service, Platform::Gemini, "g5-gemini");
    assert_eq!(gemini.supported_models, vec!["date.1-thinking"]);
    assert!(
        redis
            .try_enter_account_dispatch_queue(Platform::Claude, "g5-c-q", 10, 60)
            .await
            .unwrap()
    );
    for lease in ["g5-g-q1", "g5-g-q2"] {
        assert!(
            redis
                .try_enter_account_dispatch_queue(Platform::Gemini, lease, 10, 60)
                .await
                .unwrap()
        );
    }
    let app = crate::admin::create_admin_router(crate::admin::middleware::AdminState::new(
        "g5-admin-key-12345678",
        service,
    ));
    for (query, count, queued) in [
        ("?platform=gemini", 1, 2),
        ("?platform=claude", 1, 1),
        ("", 2, 3),
        ("?platform=gemini", 1, 2),
    ] {
        let (status, list) = request(&app, "GET", &format!("/accounts{query}"), Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["accounts"].as_array().unwrap().len(), count);
        let (status, status_body) = request(
            &app,
            "GET",
            &format!("/accounts/status{query}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(status_body["accounts"].as_array().unwrap().len(), count);
        assert_eq!(status_body["summary"]["total"], count);
        assert_eq!(status_body["summary"]["queuedRequests"], queued);
        if query.is_empty() {
            assert_eq!(status_body["byPlatform"]["claude"]["total"], 1);
            assert_eq!(status_body["byPlatform"]["gemini"]["total"], 1);
        } else {
            let platform = if query.contains("gemini") {
                "gemini"
            } else {
                "claude"
            };
            assert!(
                status_body["accounts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v["account"]["platform"] == platform)
            );
        }
    }
    for path in [
        "/accounts?platform=unknown",
        "/accounts/status?platform=unknown",
        "/audit-logs?platform=unknown",
        "/audit-logs/account-summary?platform=unknown",
    ] {
        assert_eq!(
            request(&app, "GET", path, Value::Null).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let (status, effective) = request(
        &app,
        "GET",
        &format!("/accounts/{}/effective", gemini.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(effective["platform"], "gemini");
    assert_eq!(
        effective["capacityPartition"],
        json!({"platform":"gemini","globalMaxConcurrentRequests":5,"maxQueuedRequests":7})
    );
    assert_eq!(
        effective["parameters"]["preOutputStreamRetryMode"],
        "enabled"
    );
    let (_, effective) = request(
        &app,
        "GET",
        &format!("/accounts/{}/effective", claude.id),
        Value::Null,
    )
    .await;
    assert_eq!(effective["parameters"]["globalMaxConcurrentRequests"], 17);
    assert_eq!(
        effective["parameters"]["preOutputStreamRetryMode"],
        "early_commit"
    );
    let (status, copied) = request(
        &app,
        "POST",
        &format!("/accounts/{}/copy", claude.id),
        json!({"targetPlatform":"gemini"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(copied["platform"], "gemini");
    assert_eq!(
        copied["resetFields"],
        json!([
            "authType",
            "headerProfile",
            "appendBetaQuery",
            "supportedModels",
            "modelMappingRules"
        ])
    );
    assert_eq!(copied["authType"], "x_goog_api_key");
    assert_eq!(copied["supportedModels"], json!([]));
    let (status, same) = request(
        &app,
        "POST",
        &format!("/accounts/{}/copy", gemini.id),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(same["resetFields"], json!([]));
    let (status, _) = request(
        &app,
        "PUT",
        &format!("/accounts/{}", gemini.id),
        json!({"platform":"claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let changed = postgres
        .set_account_supported_models(
            gemini.id,
            vec!["models/New.2-thinking".into(), "NEW.2-thinking".into()],
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.supported_models, vec!["new.2-thinking"]);
    for (platform, leases) in [
        (Platform::Claude, vec!["g5-c-q"]),
        (Platform::Gemini, vec!["g5-g-q1", "g5-g-q2"]),
    ] {
        for lease in leases {
            redis
                .leave_account_dispatch_queue(platform, lease)
                .await
                .unwrap();
        }
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_http_filter_and_summary_use_persisted_platform_after_account_deletion() {
    let Some((service, postgres, _redis)) = setup().await else {
        return;
    };
    let claude = create(&service, Platform::Claude, "g5-audit-c");
    let gemini = create(&service, Platform::Gemini, "g5-audit-g");
    for (id, platform) in [(claude.id, Platform::Claude), (gemini.id, Platform::Gemini)] {
        postgres.record_admin_audit_log("synthetic","account_account_event","account",Some(&id.to_string()),true,None,
            json!({"accountEvent":"manual_disabled","accountSource":"external","platform":platform,"accountLabel":"same-label"})).await.unwrap();
    }
    postgres
        .record_admin_audit_log(
            "legacy",
            "account_account_event",
            "account",
            Some("900000"),
            true,
            None,
            json!({"accountEvent":"manual_disabled","accountSource":"external"}),
        )
        .await
        .unwrap();
    postgres
        .record_admin_audit_log(
            "capture",
            "account_account_event",
            "account",
            Some(&gemini.id.to_string()),
            true,
            None,
            json!({"accountEvent":"cooldown_started","accountSource":"external"}),
        )
        .await
        .unwrap();
    postgres
        .record_admin_audit_log(
            "global",
            "update_routes",
            "routes",
            None,
            true,
            None,
            json!({}),
        )
        .await
        .unwrap();
    postgres.soft_delete_account(gemini.id).await.unwrap();
    let app = crate::admin::create_admin_router(crate::admin::middleware::AdminState::new(
        "g5-admin-key-12345678",
        service,
    ));
    for (platform, count) in [("claude", 2), ("gemini", 1)] {
        let (status, body) = request(
            &app,
            "GET",
            &format!("/audit-logs?accountEvents=true&platform={platform}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["records"].as_array().unwrap().len(),
            count + usize::from(platform == "gemini")
        );
        assert!(
            body["records"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["platform"] == platform)
        );
        let (status, body) = request(
            &app,
            "GET",
            &format!("/audit-logs/account-summary?platform={platform}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["event"] == "manual_disabled")
                .unwrap(),
            &json!({"event":"manual_disabled","events":count,"accounts":count})
        );
    }
    let (status, body) = request(&app, "GET", "/audit-logs?accountEvents=true", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["records"].as_array().unwrap().len(), 4);
    let (_, body) = request(
        &app,
        "GET",
        "/audit-logs?platform=gemini&limit=1&page=1",
        Value::Null,
    )
    .await;
    assert!(
        body["records"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["platform"] == "gemini")
    );
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_http_options_preview_and_effective_route_report_platform_applicability() {
    use crate::admin::route_scenarios::{
        AccountRoutePolicy, RoutePolicy, RouteScenarioContent, SaveRouteScenarioRequest,
    };
    let Some((service, postgres, _redis)) = setup().await else {
        return;
    };
    let claude = create(&service, Platform::Claude, "g5-scenario-c");
    let gemini = create(&service, Platform::Gemini, "g5-scenario-g");
    let disabled = create(&service, Platform::Gemini, "g5-scenario-off");
    service
        .set_account_enabled(
            disabled.id,
            crate::accounts::SetAccountEnabledRequest { enabled: false },
        )
        .unwrap();
    let mut routes = service.get_routes();
    routes.route_mut("/gemini/cc");
    // 生效路由读的是当前配置：先加一条 Gemini 路由 /gemini/cc，再用同一份路由建场景。
    let routes = service.update_routes(routes).unwrap();
    let scenario = service
        .create_route_scenario(SaveRouteScenarioRequest {
            name: "g5-platform-scenario".into(),
            description: None,
            content: RouteScenarioContent {
                routes,
                external_accounts: vec![
                    AccountRoutePolicy {
                        id: claude.id,
                        policy: RoutePolicy::default(),
                    },
                    AccountRoutePolicy {
                        id: gemini.id,
                        policy: RoutePolicy::default(),
                    },
                    AccountRoutePolicy {
                        id: disabled.id,
                        policy: RoutePolicy::default(),
                    },
                ],
            },
        })
        .unwrap();
    let app = crate::admin::create_admin_router(crate::admin::middleware::AdminState::new(
        "g5-admin-key-12345678",
        service,
    ));
    let (status, options) = request(&app, "GET", "/route-scenarios/options", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let options = options["externalAccounts"].as_array().unwrap();
    assert_eq!(
        options.iter().filter(|v| v["platform"] == "claude").count(),
        1
    );
    assert_eq!(
        options.iter().filter(|v| v["platform"] == "gemini").count(),
        2
    );
    let (status, preview) = request(
        &app,
        "GET",
        &format!("/route-scenarios/{}/preview", scenario.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        preview["availableExternalAccountsByPlatform"]["claude"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![claude.id]
    );
    assert_eq!(
        preview["availableExternalAccountsByPlatform"]["gemini"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![gemini.id]
    );
    assert_eq!(
        preview["availabilityDefinition"],
        "enabled_and_not_auto_disabled; temporary_cooldown_and_capacity_not_evaluated"
    );
    assert!(
        preview["uncoveredExternalRoutesByPlatform"]["gemini"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let (status, effective) = request(
        &app,
        "GET",
        "/routes/effective?prefix=/gemini/cc",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(effective["platform"], "gemini");
    assert_eq!(effective["prefix"], "/gemini/cc");
    assert!(effective.get("publicPrefix").is_none());
    let ignored = effective["ignoredParameters"].as_array().unwrap();
    assert!(ignored.contains(&json!("features.historySanitize")));
    assert!(ignored.contains(&json!("cachePolicy.creationControl")));
    assert!(ignored.contains(&json!("cacheTtl.account")));
    assert!(!ignored.contains(&json!("features.returnRequestModel")));
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routes_http_preserves_wire_format_and_rejects_stale_forms() {
    use axum::http::header::{ETAG, IF_MATCH};
    let Some((mut service, postgres, _redis)) = setup().await else {
        return;
    };
    let initial = postgres
        .save_runtime_config_returning_version(&service.runtime.snapshot())
        .await
        .unwrap();
    let config = postgres.load_runtime_config().await.unwrap().unwrap();
    service.runtime =
        crate::config::runtime::RuntimeConfigStore::new(config, Some(postgres.clone()));
    let app = crate::admin::create_admin_router(crate::admin::middleware::AdminState::new(
        "g5-admin-key-12345678",
        service,
    ));
    let send = |method: &str, tag: Option<&str>, payload: &Value| {
        let mut builder = Request::builder()
            .method(method)
            .uri("/routes")
            .header("x-api-key", "g5-admin-key-12345678")
            .header("content-type", "application/json");
        if let Some(tag) = tag {
            builder = builder.header(IF_MATCH, tag)
        }
        app.clone()
            .oneshot(builder.body(Body::from(payload.to_string())).unwrap())
    };
    let get = send("GET", None, &Value::Null).await.unwrap();
    assert_eq!(get.status(), StatusCode::OK);
    let tag = get.headers()[ETAG].to_str().unwrap().to_owned();
    assert_eq!(tag, format!("\"{initial}\""));
    let mut routes: Value = serde_json::from_slice(
        &axum::body::to_bytes(get.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(routes.is_array());
    routes[0]["retryMaxAttempts"] = json!(2);
    let put = send("PUT", Some(&tag), &routes).await.unwrap();
    assert_eq!(put.status(), StatusCode::OK);
    let version = put.headers()[ETAG].to_str().unwrap().to_owned();
    assert_eq!(version, format!("\"{}\"", initial + 1));
    for bad in [&tag[..], "broken", "W/\"2\""] {
        routes[0]["retryMaxAttempts"] = json!(1);
        assert_eq!(
            send("PUT", Some(bad), &routes).await.unwrap().status(),
            StatusCode::PRECONDITION_FAILED
        );
    }
    let loaded = postgres.load_runtime_config().await.unwrap().unwrap();
    assert_eq!(loaded.routes.routes[0].retry_max_attempts, Some(2));
    assert_eq!(loaded.storage_revision, Some(initial + 1));
    assert_eq!(
        send("PUT", None, &routes).await.unwrap().status(),
        StatusCode::OK
    );
    postgres.drop_test_schema().await.unwrap();
}

#[path = "configuration_lifecycle_tests.rs"]
mod configuration_lifecycle_tests;
