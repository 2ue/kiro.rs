//! 单平台路由的网关级验证：真实 Router、PostgreSQL、Redis 与本地 mock 上游，全程不访问真实上游。
//!
//! 一条路由只属于一个平台，地址以平台开头（`/claude[/{name}]`、`/gemini[/{name}]`）：两个协议共用的模型列表 /
//! 模型详情路径、同名模型的调度都跟着路由的平台走；不带平台的地址不属于任何路由。
use super::gemini_g4::{MockUpstream, Reply, send};
use super::platform_strategy_binding::{
    DOWNSTREAM_KEY, MODEL, RECORDED_NONSTREAM_REQUEST, RECORDED_NONSTREAM_RESPONSE, UPSTREAM_KEY,
    create_platform_pool, gateway_test_config, router_with_config, send_claude,
};
use super::*;
use crate::config::routes::{RouteConfig, RoutesConfig};
use crate::models::catalog::{MANUAL_SOURCE, ModelCapabilitiesCatalog, ModelCapabilityItem};
use crate::usage::UsageRecorder;
use axum::Router;
use serde_json::{Value, json};
use tower::ServiceExt;

/// 两个平台的账号都声明支持的同名模型。
const SHARED_MODEL: &str = "shared-model";
const CLAUDE_ONLY_MODEL: &str = "claude-only-model";
const GEMINI_ONLY_MODEL: &str = "gemini-only-model";
const CLAUDE_ROUTE: &str = "/claude/sp-claude";
const GEMINI_ROUTE: &str = "/gemini/sp";

pub(super) fn claude_reply(model: &str) -> Value {
    json!({
        "id": "msg_single_platform", "type": "message", "role": "assistant", "model": model,
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 12, "output_tokens": 5,
            "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}
    })
}

pub(super) fn claude_request(model: &str) -> Value {
    json!({
        "model": model, "max_tokens": 32,
        "messages": [{"role": "user", "content": "hello"}]
    })
}

pub(super) fn gemini_call(prefix: &str, model: &str) -> String {
    format!("{prefix}/v1beta/models/{model}:generateContent?key={DOWNSTREAM_KEY}")
}

fn catalog_item(platform: Platform, model: &str) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform,
        model: model.to_string(),
        listed: true,
        display_name: model.to_string(),
        description: None,
        max_input_tokens: Some(200_000),
        max_output_tokens: Some(8_192),
        supports_prompt_caching: None,
        supported_input_types: vec!["TEXT".to_string()],
        source: Some(MANUAL_SOURCE.to_string()),
    }
}

/// 模型目录：同名模型在两个平台各登记一次，另外各有一个平台独有的模型。
fn shared_catalog() -> Arc<ModelCapabilitiesCatalog> {
    let catalog = ModelCapabilitiesCatalog::new();
    for (platform, model) in [
        (Platform::Claude, SHARED_MODEL),
        (Platform::Claude, CLAUDE_ONLY_MODEL),
        (Platform::Gemini, SHARED_MODEL),
        (Platform::Gemini, GEMINI_ONLY_MODEL),
    ] {
        catalog.upsert_manual_model_for_platform(platform, catalog_item(platform, model));
    }
    Arc::new(catalog)
}

fn platform_route(prefix: &str, platform: Platform) -> RouteConfig {
    let mut route = RouteConfig::new(prefix);
    assert_eq!(route.platform, platform, "{prefix}");
    route.cache_policy.cache_type = Some(PromptCacheStrategyType::NoCache);
    route
}

pub(super) async fn get(app: Router, path: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut request = axum::http::Request::builder().method("GET").uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = timeout(
        Duration::from_secs(6),
        app.oneshot(request.body(axum::body::Body::empty()).unwrap()),
    )
    .await
    .expect("router headers deadline")
    .unwrap();
    let status = response.status();
    let body = timeout(
        Duration::from_secs(6),
        axum::body::to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .expect("router body deadline")
    .unwrap();
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("{path}: {}", String::from_utf8_lossy(&body)));
    (status, value)
}

/// Claude 协议的模型列表：`data[].id`。
pub(super) fn claude_model_ids(body: &Value) -> Vec<String> {
    assert!(
        body.get("models").is_none(),
        "不是 Claude 协议的列表：{body}"
    );
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("不是 Claude 协议的列表：{body}"))
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_string())
        .collect()
}

/// Gemini 协议的模型列表：`models[].name`，形如 `models/{id}`。
pub(super) fn gemini_model_names(body: &Value) -> Vec<String> {
    assert!(body.get("data").is_none(), "不是 Gemini 协议的列表：{body}");
    body["models"]
        .as_array()
        .unwrap_or_else(|| panic!("不是 Gemini 协议的列表：{body}"))
        .iter()
        .map(|model| model["name"].as_str().unwrap().to_string())
        .collect()
}

pub(super) fn assert_claude_error(body: &Value, label: &str) {
    assert_eq!(body["type"], "error", "{label}: {body}");
    assert!(body["error"]["type"].is_string(), "{label}: {body}");
}

pub(super) fn assert_gemini_error(body: &Value, status: &str, label: &str) {
    assert_eq!(body["error"]["status"], status, "{label}: {body}");
    assert!(body.get("type").is_none(), "{label}: {body}");
}

struct SharedModelGateway {
    app: Router,
    recorder: Arc<UsageRecorder>,
    claude_upstream: MockUpstream,
    gemini_upstream: MockUpstream,
    postgres: Arc<PostgresStore>,
}

/// 两条路由各属一个平台；两个平台各有一个账号，都声明支持同名模型。
async fn shared_model_gateway() -> Option<SharedModelGateway> {
    let (manager, postgres) = test_account_manager().await?;
    let claude_upstream = MockUpstream::start(Reply::json(claude_reply(SHARED_MODEL))).await;
    let gemini_upstream = MockUpstream::start(Reply::json(
        serde_json::from_str(RECORDED_NONSTREAM_RESPONSE).unwrap(),
    ))
    .await;
    create_platform_pool(
        &postgres,
        "single-claude",
        &claude_upstream,
        Platform::Claude,
        &[SHARED_MODEL, CLAUDE_ONLY_MODEL],
    )
    .await;
    create_platform_pool(
        &postgres,
        "single-gemini",
        &gemini_upstream,
        Platform::Gemini,
        &[SHARED_MODEL, GEMINI_ONLY_MODEL],
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(32));
    let mut config = gateway_test_config();
    config.routes.routes.extend([
        platform_route(CLAUDE_ROUTE, Platform::Claude),
        platform_route(GEMINI_ROUTE, Platform::Gemini),
    ]);
    let app = router_with_config(manager, recorder.clone(), config, shared_catalog());
    Some(SharedModelGateway {
        app,
        recorder,
        claude_upstream,
        gemini_upstream,
        postgres,
    })
}

#[tokio::test]
async fn shared_model_paths_answer_in_the_protocol_of_the_route_platform() {
    let Some(gateway) = shared_model_gateway().await else {
        return;
    };
    let app = &gateway.app;
    let bearer = format!("Bearer {DOWNSTREAM_KEY}");

    // Claude 路由：`/v1/models` 按 Claude 协议返回，只有 Claude 账号能接的模型。
    for headers in [
        vec![("x-api-key", DOWNSTREAM_KEY)],
        vec![("authorization", bearer.as_str())],
    ] {
        let (status, body) = get(app.clone(), &format!("{CLAUDE_ROUTE}/v1/models"), &headers).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let ids = claude_model_ids(&body);
        assert!(ids.iter().any(|id| id == SHARED_MODEL), "{ids:?}");
        assert!(ids.iter().any(|id| id == CLAUDE_ONLY_MODEL), "{ids:?}");
        assert!(!ids.iter().any(|id| id == GEMINI_ONLY_MODEL), "{ids:?}");
    }

    // Gemini 路由：同一个 `/v1/models` 路径按 Gemini 协议返回；用 Claude 客户端习惯的 Bearer 带 Key
    // 也一样，归属只看路由的平台。`/v1beta/models` 给出同一份列表。
    let mut gemini_lists = Vec::new();
    for (path, headers) in [
        (
            format!("{GEMINI_ROUTE}/v1/models"),
            vec![("authorization", bearer.as_str())],
        ),
        (
            format!("{GEMINI_ROUTE}/v1/models"),
            vec![("x-goog-api-key", DOWNSTREAM_KEY)],
        ),
        (
            format!("{GEMINI_ROUTE}/v1/models?key={DOWNSTREAM_KEY}"),
            vec![],
        ),
        (
            format!("{GEMINI_ROUTE}/v1beta/models?key={DOWNSTREAM_KEY}"),
            vec![],
        ),
    ] {
        let (status, body) = get(app.clone(), &path, &headers).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        let mut names = gemini_model_names(&body);
        names.sort();
        assert_eq!(
            names,
            vec![
                format!("models/{GEMINI_ONLY_MODEL}"),
                format!("models/{SHARED_MODEL}"),
            ],
            "{path}"
        );
        gemini_lists.push(names);
    }
    assert!(gemini_lists.windows(2).all(|pair| pair[0] == pair[1]));

    // Claude 路由上用 Gemini 的带 Key 方式（查询串 key）不会变成 Gemini 协议：
    // 仍由 Claude 协议处理，按 Claude 的规则判定没带 Key。
    let (status, body) = get(
        app.clone(),
        &format!("{CLAUDE_ROUTE}/v1/models?key={DOWNSTREAM_KEY}"),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_claude_error(&body, "claude route with query key");
    // Gemini 路由不带 Key：按 Gemini 协议报鉴权失败。
    let (status, body) = get(app.clone(), &format!("{GEMINI_ROUTE}/v1/models"), &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_gemini_error(&body, "UNAUTHENTICATED", "gemini route without key");

    // 模型详情同理：同名模型在两条路由上各按自己平台的协议返回。
    let (status, body) = get(
        app.clone(),
        &format!("{CLAUDE_ROUTE}/v1/models/{SHARED_MODEL}"),
        &[("x-api-key", DOWNSTREAM_KEY)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], SHARED_MODEL);
    assert!(body.get("name").is_none(), "{body}");
    let (status, body) = get(
        app.clone(),
        &format!("{GEMINI_ROUTE}/v1/models/{SHARED_MODEL}"),
        &[("authorization", bearer.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], format!("models/{SHARED_MODEL}"));
    assert!(body.get("id").is_none(), "{body}");

    // 另一个平台独有的模型在这条路由上查不到，错误体也是路由平台的协议。
    let (status, body) = get(
        app.clone(),
        &format!("{CLAUDE_ROUTE}/v1/models/{GEMINI_ONLY_MODEL}"),
        &[("x-api-key", DOWNSTREAM_KEY)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_claude_error(&body, "gemini-only model on claude route");
    let (status, body) = get(
        app.clone(),
        &format!("{GEMINI_ROUTE}/v1/models/{CLAUDE_ONLY_MODEL}"),
        &[("authorization", bearer.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_gemini_error(&body, "NOT_FOUND", "claude-only model on gemini route");

    // 模型列表 / 详情都是本地应答，不会打到上游。
    assert!(gateway.claude_upstream.requests().is_empty());
    assert!(gateway.gemini_upstream.requests().is_empty());
    gateway.postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn a_model_name_shared_by_both_platforms_dispatches_to_the_route_platform_only() {
    let Some(gateway) = shared_model_gateway().await else {
        return;
    };
    let app = &gateway.app;

    // Claude 路由调同名模型：只会到 Claude 账号的上游。
    let (status, headers, body) = send_claude(
        app.clone(),
        &format!("{CLAUDE_ROUTE}/v1/messages"),
        &claude_request(SHARED_MODEL),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["type"], "message");
    assert_eq!(value["model"], SHARED_MODEL);
    let usage =
        wait_for_usage_record(&gateway.recorder, headers["request-id"].to_str().unwrap()).await;
    assert_eq!(usage.platform, Platform::Claude);
    assert_eq!(usage.endpoint, format!("{CLAUDE_ROUTE}/v1/messages"));
    assert_eq!(gateway.claude_upstream.requests().len(), 1);
    assert_eq!(
        gateway.claude_upstream.requests()[0].uri.path(),
        "/v1/messages"
    );
    assert!(gateway.gemini_upstream.requests().is_empty());

    // Gemini 路由调同名模型：只会到 Gemini 账号的上游。
    let (status, headers, body) = send(
        app.clone(),
        &gemini_call(GEMINI_ROUTE, SHARED_MODEL),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert!(value["candidates"].is_array(), "{value}");
    assert_eq!(value["modelVersion"], SHARED_MODEL);
    let usage =
        wait_for_usage_record(&gateway.recorder, headers["request-id"].to_str().unwrap()).await;
    assert_eq!(usage.platform, Platform::Gemini);
    assert_eq!(
        usage.endpoint,
        format!("{GEMINI_ROUTE}/v1beta/models/{{model}}:generateContent")
    );
    let sent = gateway.gemini_upstream.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].uri.path(),
        format!("/v1beta/models/{SHARED_MODEL}:generateContent")
    );
    assert_eq!(sent[0].headers["x-goog-api-key"], UPSTREAM_KEY);
    assert_eq!(gateway.claude_upstream.requests().len(), 1);

    // 用错协议：路由不接另一个平台的请求，按请求所用的协议返回 404，也不会打到任何上游。
    let (status, _, body) = send_claude(
        app.clone(),
        &format!("{GEMINI_ROUTE}/v1/messages"),
        &claude_request(SHARED_MODEL),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_claude_error(
        &serde_json::from_slice(&body).unwrap(),
        "claude protocol on gemini route",
    );
    let (status, _, body) = send(
        app.clone(),
        &gemini_call(CLAUDE_ROUTE, SHARED_MODEL),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_gemini_error(
        &serde_json::from_slice(&body).unwrap(),
        "NOT_FOUND",
        "gemini protocol on claude route",
    );

    // 另一个平台独有的模型在这条路由上调不通，不会借用另一个平台的账号。
    let (status, _, _) = send_claude(
        app.clone(),
        &format!("{CLAUDE_ROUTE}/v1/messages"),
        &claude_request(GEMINI_ONLY_MODEL),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    let (status, _, _) = send(
        app.clone(),
        &gemini_call(GEMINI_ROUTE, CLAUDE_ONLY_MODEL),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(gateway.claude_upstream.requests().len(), 1);
    assert_eq!(gateway.gemini_upstream.requests().len(), 1);
    gateway.postgres.drop_test_schema().await.unwrap();
}

/// 路由键就是地址：两个平台各自的默认路由、同名的命名路由互不干扰；不带平台的地址不属于任何路由，
/// 一律 404，也不会打到上游。
#[tokio::test]
async fn platform_prefixed_routes_serve_and_addresses_without_a_platform_are_not_routes() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let claude_upstream = MockUpstream::start(Reply::json(claude_reply("claude-sonnet-4-5"))).await;
    let gemini_upstream = MockUpstream::start(Reply::json(
        serde_json::from_str(RECORDED_NONSTREAM_RESPONSE).unwrap(),
    ))
    .await;
    create_platform_pool(
        &postgres,
        "prefixed-claude",
        &claude_upstream,
        Platform::Claude,
        &[],
    )
    .await;
    create_platform_pool(
        &postgres,
        "prefixed-gemini",
        &gemini_upstream,
        Platform::Gemini,
        &[MODEL, "gemini-other"],
    )
    .await;
    manager.invalidate_static_pool_snapshot();

    // 内置的四条 Claude 路由之外：两条 Claude 命名路由、Gemini 的默认路由和两条命名路由（其中 /gemini/both
    // 与 /claude/both 同名，并且带模型规则）。写成 JSON 再读入，与存储里的形态一致。
    let mut stored = serde_json::to_value(RoutesConfig::default()).unwrap();
    stored.as_array_mut().unwrap().extend([
        json!({"id": 21, "prefix": "/claude/old", "name": "old",
            "cachePolicy": {"cacheType": "no_cache"}}),
        json!({"id": 22, "prefix": "/claude/both", "name": "both",
            "cachePolicy": {"cacheType": "no_cache"}}),
        json!({"id": 23, "prefix": "/gemini", "name": "gemini default",
            "cachePolicy": {"cacheType": "no_cache"}}),
        json!({"id": 24, "prefix": "/gemini/both", "name": "both (Gemini)", "platform": "gemini",
            "cachePolicy": {"cacheType": "no_cache"},
            "modelRule": {"mode": "allow_list", "rules": [format!("models/{MODEL}")]}}),
        json!({"id": 25, "prefix": "/gemini/gonly", "name": "gonly",
            "cachePolicy": {"cacheType": "no_cache"}}),
    ]);
    let routes: RoutesConfig = serde_json::from_value(stored).unwrap();
    let platform_of = |prefix: &str| {
        routes
            .routes
            .iter()
            .find(|route| route.prefix == prefix)
            .map(|route| route.platform)
    };
    for prefix in [
        "/claude",
        "/claude/cc",
        "/claude/ha",
        "/claude/na",
        "/claude/old",
        "/claude/both",
    ] {
        assert_eq!(platform_of(prefix), Some(Platform::Claude), "{prefix}");
    }
    for prefix in ["/gemini", "/gemini/both", "/gemini/gonly"] {
        assert_eq!(platform_of(prefix), Some(Platform::Gemini), "{prefix}");
    }

    let recorder = Arc::new(UsageRecorder::new(32));
    let mut config = gateway_test_config();
    config.routes = routes;
    let app = router_with_config(
        manager,
        recorder.clone(),
        config,
        Arc::new(ModelCapabilitiesCatalog::unrestricted()),
    );

    // Claude 协议：默认路由、内置路由、命名路由都可用，用量记录里的 endpoint 就是请求地址。
    let claude_body = claude_request("claude-sonnet-4-5");
    let claude_paths = [
        "/claude/v1/messages",
        "/claude/cc/v1/messages",
        "/claude/old/v1/messages",
        "/claude/both/v1/messages",
    ];
    for path in claude_paths {
        let (status, headers, body) = send_claude(app.clone(), path, &claude_body).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{path}: {}",
            String::from_utf8_lossy(&body)
        );
        let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(usage.platform, Platform::Claude, "{path}");
        assert_eq!(usage.endpoint, path);
    }
    assert_eq!(claude_upstream.requests().len(), claude_paths.len());

    // Gemini 协议：默认路由 /gemini 与命名路由都可用。
    let gemini_prefixes = ["/gemini", "/gemini/both", "/gemini/gonly"];
    for prefix in gemini_prefixes {
        let (status, headers, body) = send(
            app.clone(),
            &gemini_call(prefix, MODEL),
            "application/json",
            RECORDED_NONSTREAM_REQUEST.as_bytes(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{prefix}: {}",
            String::from_utf8_lossy(&body)
        );
        let usage = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(usage.platform, Platform::Gemini, "{prefix}");
        assert_eq!(
            usage.endpoint,
            format!("{prefix}/v1beta/models/{{model}}:generateContent")
        );
    }
    assert_eq!(gemini_upstream.requests().len(), gemini_prefixes.len());

    // 同名路由各管各的：/gemini/both 的模型规则不影响 /claude/both；规则外的模型在 /gemini/both 上调不通，
    // 在没有规则的 Gemini 路由上可以调。
    let (status, _, _) = send(
        app.clone(),
        &gemini_call("/gemini/both", "gemini-other"),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(gemini_upstream.requests().len(), gemini_prefixes.len());
    let (status, _, body) = send(
        app.clone(),
        &gemini_call("/gemini/gonly", "gemini-other"),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(gemini_upstream.requests().len(), gemini_prefixes.len() + 1);

    // 用错平台：Claude 路由（含没有配的 /claude/gonly）不接 Gemini 协议，按 Gemini 的格式返回 404；
    // Gemini 路由不接 Claude 协议，按 Claude 的格式返回 404。
    for prefix in [
        "/claude",
        "/claude/cc",
        "/claude/old",
        "/claude/both",
        "/claude/gonly",
    ] {
        let (status, _, body) = send(
            app.clone(),
            &gemini_call(prefix, MODEL),
            "application/json",
            RECORDED_NONSTREAM_REQUEST.as_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{prefix}");
        assert_gemini_error(&serde_json::from_slice(&body).unwrap(), "NOT_FOUND", prefix);
    }
    for prefix in gemini_prefixes {
        let (status, _, body) =
            send_claude(app.clone(), &format!("{prefix}/v1/messages"), &claude_body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{prefix}");
        assert_claude_error(&serde_json::from_slice(&body).unwrap(), prefix);
    }

    // 不带平台的地址（升级前的写法）不属于任何路由：两种协议的请求都是 404。
    for path in [
        "/v1/messages",
        "/cc/v1/messages",
        "/ha/v1/messages",
        "/na/v1/messages",
        "/dfcache/old/v1/messages",
        "/old/v1/messages",
    ] {
        let (status, _, body) = send_claude(app.clone(), path, &claude_body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_claude_error(&serde_json::from_slice(&body).unwrap(), path);
    }
    for prefix in ["", "/cc", "/dfcache/both", "/both", "/gonly"] {
        let (status, _, _) = send(
            app.clone(),
            &gemini_call(prefix, MODEL),
            "application/json",
            RECORDED_NONSTREAM_REQUEST.as_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{prefix}");
    }
    assert_eq!(claude_upstream.requests().len(), claude_paths.len());
    assert_eq!(gemini_upstream.requests().len(), gemini_prefixes.len() + 1);
    postgres.drop_test_schema().await.unwrap();
}
