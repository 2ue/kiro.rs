//! 模型清单维护接口的 HTTP 级测试：真实管理端 Router、PostgreSQL、Redis；账号上游用本地 mock，不访问真实上游。
use super::*;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

const ADMIN_KEY: &str = "model-catalog-admin-key-12345678";

/// 只会回模型列表的 mock 上游：任何路径都返回同一份应答，并记下被请求了几次。
struct ModelsUpstream {
    base_url: String,
    hits: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ModelsUpstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ModelsUpstream {
    async fn start(status: StatusCode, body: Value) -> Self {
        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new().fallback({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                let body = body.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (status, axum::Json(body))
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base_url,
            hits,
            task,
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn claude_models(ids: &[&str]) -> Value {
    json!({ "data": ids.iter().map(|id| json!({"id": id, "type": "model"})).collect::<Vec<_>>() })
}

fn gemini_models(ids: &[&str]) -> Value {
    json!({ "models": ids.iter().map(|id| json!({
        "name": format!("models/{id}"),
        "supportedGenerationMethods": ["generateContent"]
    })).collect::<Vec<_>>() })
}

async fn setup() -> Option<(Router, Arc<PostgresStore>)> {
    let postgres_url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let redis_url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL")?;
    let mut config = Config::default();
    config.postgres.url = Some(postgres_url);
    config.redis.url = Some(redis_url);
    config.redis.key_prefix = format!("claude_pool:test:model_catalog:{}", uuid::Uuid::new_v4());
    config.accounts.enabled = true;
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
        request_api_key_store: Arc::new(RequestApiKeyStore::new(["model-catalog-request-key"])),
        request_admission: Arc::new(RequestAdmissionController::new(
            crate::config::RequestAdmissionConfig::disabled(),
        )),
        account_manager: Arc::new(DispatchManager::new(postgres.clone(), redis)),
    });
    let app = crate::admin::create_admin_router(crate::admin::middleware::AdminState::new(
        ADMIN_KEY, service,
    ));
    Some((app, postgres))
}

async fn request(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("x-api-key", ADMIN_KEY)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("不是数组: {value}"))
        .iter()
        .map(|item| item.as_str().unwrap().to_string())
        .collect()
}

fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

/// 清单应答（`models` 数组）里的模型名，按名字排序。
fn model_ids(status: &Value) -> Vec<String> {
    sorted(
        status["models"]
            .as_array()
            .unwrap_or_else(|| panic!("没有 models: {status}"))
            .iter()
            .map(|item| item["model"].as_str().unwrap().to_string())
            .collect(),
    )
}

fn model_entry<'a>(status: &'a Value, model: &str) -> &'a Value {
    status["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["model"] == model)
        .unwrap_or_else(|| panic!("{model} 不在清单里: {status}"))
}

async fn catalog(app: &Router, platform: &str) -> Value {
    let (status, body) = request(
        app,
        "GET",
        &format!("/model-capabilities?platform={platform}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// 库里存的清单，按名字排序；`None` 表示这个平台从没写入过。
async fn stored_ids(postgres: &PostgresStore, platform: Platform) -> Option<Vec<String>> {
    postgres
        .load_model_capabilities_status_for_platform(platform)
        .await
        .unwrap()
        .map(|status| sorted(status.models.into_iter().map(|item| item.model).collect()))
}

fn builtin_ids(platform: Platform) -> Vec<String> {
    sorted(
        ModelCapabilitiesCatalog::seed_status_for_platform(platform)
            .models
            .into_iter()
            .map(|item| item.model)
            .collect(),
    )
}

async fn create_account(postgres: &PostgresStore, spec: Value) -> Account {
    postgres
        .create_account(serde_json::from_value(spec).unwrap())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_maintenance_over_http_persists_every_change() {
    let Some((app, postgres)) = setup().await else {
        return;
    };

    // 维护接口都要管理密钥。
    let unauthenticated = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/model-capabilities/clear?platform=gemini")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    // 内置模型表。
    let (status, builtin) = request(&app, "GET", "/model-capabilities/builtin", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{builtin}");
    for platform in Platform::ALL {
        let ids = sorted(
            builtin["byPlatform"][platform.as_str()]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["model"].as_str().unwrap().to_string())
                .collect(),
        );
        assert_eq!(ids, builtin_ids(platform));
    }
    let (_, gemini_only) = request(
        &app,
        "GET",
        "/model-capabilities/builtin?platform=gemini",
        Value::Null,
    )
    .await;
    assert_eq!(gemini_only["byPlatform"].as_object().unwrap().len(), 1);
    assert!(gemini_only["byPlatform"]["gemini"].is_array());

    // 清空 Gemini：内存和库里都是空清单，Claude 不受影响。
    let (status, cleared) = request(
        &app,
        "POST",
        "/model-capabilities/clear?platform=gemini",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["platform"], "gemini");
    assert_eq!(
        sorted(strings(&cleared["removed"])),
        builtin_ids(Platform::Gemini)
    );
    assert!(model_ids(&cleared["status"]).is_empty());
    let gemini = catalog(&app, "gemini").await;
    assert!(model_ids(&gemini).is_empty());
    assert_eq!(gemini["available"], false);
    assert_eq!(
        stored_ids(&postgres, Platform::Gemini).await,
        Some(Vec::new()),
        "空清单要落库，重启后才不会回到内置模型表"
    );
    assert!(
        postgres
            .load_or_init_model_catalog_for_platform(Platform::Gemini)
            .await
            .unwrap()
            .models
            .is_empty()
    );
    assert_eq!(
        model_ids(&catalog(&app, "claude").await),
        builtin_ids(Platform::Claude)
    );

    // 批量添加：内置模型带内置信息；其它名字只有名字，或按 inheritFrom 抄能力信息；重复的跳过。
    let add = json!({
        "platform": "gemini",
        "listed": false,
        "models": [
            "Gemini-4-Carbon",
            { "model": "relay/custom@1", "inheritFrom": "gemini-4-carbon" },
            "plain-name",
            "models/gemini-4-carbon"
        ]
    });
    let (status, added) = request(&app, "POST", "/model-capabilities/batch-add", add.clone()).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(
        strings(&added["added"]),
        vec!["gemini-4-carbon", "relay/custom@1", "plain-name"]
    );
    assert_eq!(strings(&added["skipped"]), vec!["gemini-4-carbon"]);
    let carbon = model_entry(&added["status"], "gemini-4-carbon");
    assert_eq!(carbon["displayName"], "Gemini 4 Carbon");
    assert_eq!(carbon["maxInputTokens"], 1_048_576);
    assert_eq!(carbon["source"], "gemini-seed");
    assert_eq!(carbon["listed"], false);
    let custom = model_entry(&added["status"], "relay/custom@1");
    assert_eq!(custom["maxInputTokens"], 1_048_576);
    assert_eq!(custom["maxOutputTokens"], 65_536);
    assert_eq!(custom["source"], "manual");
    assert_eq!(custom["listed"], false);
    assert!(
        strings(&custom["supportedInputTypes"]).contains(&"IMAGE".to_string()),
        "{custom}"
    );
    let plain = model_entry(&added["status"], "plain-name");
    assert!(plain["maxInputTokens"].is_null(), "{plain}");
    assert_eq!(plain["source"], "manual");
    let expected = sorted(strings(&added["added"]));
    assert_eq!(model_ids(&catalog(&app, "gemini").await), expected);
    assert_eq!(
        stored_ids(&postgres, Platform::Gemini).await,
        Some(expected.clone())
    );

    let (status, again) = request(&app, "POST", "/model-capabilities/batch-add", add).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert!(strings(&again["added"]).is_empty());
    assert_eq!(sorted(strings(&again["skipped"])), expected);

    for bad in [
        json!({"platform": "gemini", "models": ["bad name!"]}),
        json!({"platform": "gemini", "models": []}),
    ] {
        let (status, body) = request(&app, "POST", "/model-capabilities/batch-add", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(model_ids(&catalog(&app, "gemini").await), expected);

    // 名字里带斜杠和 @ 的条目照样能切换“列出”。
    let (status, body) = request(
        &app,
        "PATCH",
        "/model-capabilities/relay%2Fcustom%401/listed?platform=gemini",
        json!({"listed": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        model_entry(&catalog(&app, "gemini").await, "relay/custom@1")["listed"],
        true
    );

    // 删除不区分来源；手动填的价格随模型一起删。
    let (status, body) = request(
        &app,
        "POST",
        "/model-capabilities/manual",
        json!({
            "platform": "gemini",
            "model": "priced-model",
            "supportedInputTypes": ["TEXT"],
            "pricing": {"inputCostPerMillion": 1.0, "outputCostPerMillion": 2.0}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let priced = |body: &Value| {
        body["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["model"] == "priced-model")
    };
    let (_, prices) = request(&app, "GET", "/model-pricing?platform=gemini", Value::Null).await;
    assert!(priced(&prices), "{prices}");
    let (status, removed) = request(
        &app,
        "POST",
        "/model-capabilities/remove",
        json!({"platform": "gemini", "models": ["priced-model", "GEMINI-4-CARBON", "missing"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(
        strings(&removed["removed"]),
        vec!["priced-model", "gemini-4-carbon"]
    );
    let (_, prices) = request(&app, "GET", "/model-pricing?platform=gemini", Value::Null).await;
    assert!(!priced(&prices), "{prices}");
    for bad in [
        json!({"platform": "gemini", "models": ["missing"]}),
        json!({"platform": "gemini", "models": []}),
    ] {
        let (status, body) = request(&app, "POST", "/model-capabilities/remove", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    // 一个个删到空：不限制模型，重启后仍是空清单。
    let (status, emptied) = request(
        &app,
        "POST",
        "/model-capabilities/remove",
        json!({"platform": "gemini", "models": ["relay/custom@1", "plain-name"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{emptied}");
    assert!(model_ids(&emptied["status"]).is_empty());
    assert!(
        postgres
            .load_or_init_model_catalog_for_platform(Platform::Gemini)
            .await
            .unwrap()
            .models
            .is_empty()
    );

    // 恢复内置：清单换成内置模型表，自己加的条目移除。
    let (status, _) = request(
        &app,
        "POST",
        "/model-capabilities/batch-add",
        json!({"platform": "gemini", "models": ["plain-name"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, restored) = request(
        &app,
        "POST",
        "/model-capabilities/restore-builtin?platform=gemini",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(
        sorted(strings(&restored["added"])),
        builtin_ids(Platform::Gemini)
    );
    assert_eq!(strings(&restored["removed"]), vec!["plain-name"]);
    assert_eq!(
        model_ids(&restored["status"]),
        builtin_ids(Platform::Gemini)
    );
    assert_eq!(
        stored_ids(&postgres, Platform::Gemini).await,
        Some(builtin_ids(Platform::Gemini))
    );
    assert_eq!(
        model_entry(&restored["status"], "gemini-4-carbon")["listed"],
        true,
        "恢复后的内置模型回到默认的“列出”"
    );

    // Claude 的清单自始至终没有被这些 Gemini 操作碰过，库里也还没写过。
    assert_eq!(
        model_ids(&catalog(&app, "claude").await),
        builtin_ids(Platform::Claude)
    );
    assert_eq!(stored_ids(&postgres, Platform::Claude).await, None);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syncing_with_account_upstreams_previews_then_applies_the_builtin_intersection() {
    let Some((app, postgres)) = setup().await else {
        return;
    };
    let plain_upstream = ModelsUpstream::start(
        StatusCode::OK,
        claude_models(&["claude-opus-5-5", "Claude-Sonnet-5", "provider-only-x"]),
    )
    .await;
    let mapped_upstream =
        ModelsUpstream::start(StatusCode::OK, claude_models(&["claude-opus-5-5"])).await;
    let disabled_upstream =
        ModelsUpstream::start(StatusCode::OK, claude_models(&["claude-haiku-5-5"])).await;
    let broken_upstream = ModelsUpstream::start(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({"error": {"message": "boom"}}),
    )
    .await;
    let gemini_upstream =
        ModelsUpstream::start(StatusCode::OK, gemini_models(&["relay-only-model"])).await;

    let plain = create_account(
        &postgres,
        json!({"name": "sync-plain", "baseUrl": plain_upstream.base_url, "apiKey": "mock-key-a"}),
    )
    .await;
    // 上游只有 opus-5-5，账号把 opus-5 映射过去：opus-5 也算这个账号能接的。
    let mapped = create_account(
        &postgres,
        json!({
            "name": "sync-mapped", "baseUrl": mapped_upstream.base_url, "apiKey": "mock-key-b",
            "modelMappingRules": [{"source": "claude-opus-5", "target": "claude-opus-5-5"}]
        }),
    )
    .await;
    create_account(
        &postgres,
        json!({
            "name": "sync-disabled", "baseUrl": disabled_upstream.base_url, "apiKey": "mock-key-c",
            "enabled": false
        }),
    )
    .await;
    let broken = create_account(
        &postgres,
        json!({"name": "sync-broken", "baseUrl": broken_upstream.base_url, "apiKey": "mock-key-d"}),
    )
    .await;
    create_account(
        &postgres,
        json!({
            "platform": "gemini", "name": "sync-gemini", "baseUrl": gemini_upstream.base_url,
            "apiKey": "mock-key-g"
        }),
    )
    .await;

    // 清单里先放一个自己加的模型：同步不动它。
    let (status, _) = request(
        &app,
        "POST",
        "/model-capabilities/batch-add",
        json!({"platform": "claude", "models": ["provider-custom"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let before = model_ids(&catalog(&app, "claude").await);
    assert_eq!(before.len(), builtin_ids(Platform::Claude).len() + 1);

    // 预览：只探测 Claude 的启用账号，不改清单。
    let (status, preview) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["applied"], false);
    let account = |name: &str| {
        preview["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("{name} 不在探测结果里: {preview}"))
            .clone()
    };
    assert_eq!(preview["accounts"].as_array().unwrap().len(), 3);
    let plain_probe = account("sync-plain");
    assert_eq!(plain_probe["ok"], true);
    assert_eq!(plain_probe["accountId"], plain.id);
    assert_eq!(plain_probe["upstreamCount"], 3);
    assert_eq!(
        strings(&plain_probe["models"]),
        vec!["claude-opus-5-5", "claude-sonnet-5"]
    );
    let mapped_probe = account("sync-mapped");
    assert_eq!(mapped_probe["accountId"], mapped.id);
    assert_eq!(mapped_probe["upstreamCount"], 1);
    assert_eq!(
        strings(&mapped_probe["models"]),
        vec!["claude-opus-5", "claude-opus-5-5"]
    );
    let broken_probe = account("sync-broken");
    assert_eq!(broken_probe["ok"], false);
    assert!(
        !broken_probe["error"].as_str().unwrap().is_empty(),
        "{broken_probe}"
    );
    assert!(strings(&broken_probe["models"]).is_empty());
    // 交集按内置模型表的顺序。
    assert_eq!(
        strings(&preview["models"]),
        vec!["claude-opus-5-5", "claude-opus-5", "claude-sonnet-5"]
    );
    assert_eq!(strings(&preview["keptCustom"]), vec!["provider-custom"]);
    assert!(strings(&preview["added"]).is_empty());
    assert_eq!(
        strings(&preview["removed"]).len(),
        builtin_ids(Platform::Claude).len() - 3
    );
    // 上游自己的名字不进清单，只列出来供参考。
    assert_eq!(strings(&preview["upstreamOnly"]), vec!["provider-only-x"]);
    assert_eq!(preview["upstreamOnlyTotal"], 1);
    assert_eq!(
        (
            plain_upstream.hits(),
            mapped_upstream.hits(),
            disabled_upstream.hits(),
            broken_upstream.hits(),
            gemini_upstream.hits()
        ),
        (1, 1, 0, 1, 0),
        "停用的账号和别的平台的账号不探测"
    );
    assert_eq!(model_ids(&catalog(&app, "claude").await), before);

    // 写入：带上预览得到的名单，不再探测。
    let (status, applied) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "claude", "apply": true, "models": preview["models"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["applied"], true);
    let expected = sorted(
        [
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "provider-custom",
        ]
        .map(String::from)
        .to_vec(),
    );
    assert_eq!(model_ids(&applied["status"]), expected);
    assert_eq!(model_ids(&catalog(&app, "claude").await), expected);
    assert_eq!(
        stored_ids(&postgres, Platform::Claude).await,
        Some(expected.clone())
    );
    assert_eq!(
        (
            plain_upstream.hits(),
            mapped_upstream.hits(),
            broken_upstream.hits()
        ),
        (1, 1, 1)
    );
    assert_eq!(
        model_entry(&applied["status"], "claude-opus-5")["source"],
        "anthropic-seed"
    );
    assert_eq!(
        model_entry(&applied["status"], "provider-custom")["source"],
        "manual"
    );

    // 名单里混进内置表之外的名字：拒绝，清单不变。
    let (status, body) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "claude", "apply": true, "models": ["claude-opus-5", "provider-only-x"]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(model_ids(&catalog(&app, "claude").await), expected);

    // 一键同步：不带名单，现探测现写，结果一样。
    let (status, one_click) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "claude", "apply": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{one_click}");
    assert_eq!(one_click["applied"], true);
    assert_eq!(one_click["accounts"].as_array().unwrap().len(), 3);
    assert_eq!(model_ids(&one_click["status"]), expected);
    assert_eq!(
        (
            plain_upstream.hits(),
            mapped_upstream.hits(),
            broken_upstream.hits()
        ),
        (2, 2, 2)
    );

    // Gemini：上游报出的模型和内置表没有交集。能预览，写入被拒，清单不变。
    let (status, gemini_preview) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "gemini"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{gemini_preview}");
    assert!(strings(&gemini_preview["models"]).is_empty());
    assert_eq!(
        strings(&gemini_preview["upstreamOnly"]),
        vec!["relay-only-model"]
    );
    assert_eq!(gemini_preview["accounts"][0]["ok"], true);
    let (status, body) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "gemini", "apply": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        model_ids(&catalog(&app, "gemini").await),
        builtin_ids(Platform::Gemini)
    );

    // 所有账号都探测失败：报错并带上原因，清单不变。
    for id in [plain.id, mapped.id] {
        postgres
            .set_account_enabled(id, false)
            .await
            .unwrap()
            .unwrap();
    }
    let (status, body) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "claude", "apply": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("sync-broken"), "{body}");
    // 没有启用的账号：同样报错。
    postgres
        .set_account_enabled(broken.id, false)
        .await
        .unwrap()
        .unwrap();
    let (status, body) = request(
        &app,
        "POST",
        "/model-capabilities/sync-accounts",
        json!({"platform": "claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(model_ids(&catalog(&app, "claude").await), expected);
    postgres.drop_test_schema().await.unwrap();
}
