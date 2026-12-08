//! 对外地址的网关级验证：与线上相同的入口（`create_public_router`），真实 Router、PostgreSQL、Redis 与本地 mock
//! 上游，全程不访问真实上游。
//!
//! 地址必须以平台开头：`/claude[/{name}]/…`、`/gemini[/{name}]/…`；没有平台前缀的旧地址返回 404，过渡开关打开后才放行。
//! 网关内部（用量记录的入口、密钥的允许路由）看到的仍是内部路径，所以这些数据不用迁移。
use super::gemini_g4::{MockUpstream, Reply, send};
use super::platform_strategy_binding::{
    CLAUDE_MODEL, DOWNSTREAM_KEY, MODEL, RECORDED_NONSTREAM_REQUEST, RECORDED_NONSTREAM_RESPONSE,
    create_platform_pool, gateway_test_config, public_router_with_config, send_claude,
};
use super::single_platform_routes::{
    assert_claude_error, assert_gemini_error, claude_model_ids, claude_reply, claude_request,
    gemini_call, gemini_model_names, get,
};
use super::*;
use crate::config::RequestApiKeyPolicy;
use crate::config::routes::RouteConfig;
use crate::models::catalog::ModelCapabilitiesCatalog;
use crate::usage::UsageRecorder;
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

struct PublicGateway {
    app: Router,
    recorder: Arc<UsageRecorder>,
    claude_upstream: MockUpstream,
    gemini_upstream: MockUpstream,
    postgres: Arc<PostgresStore>,
}

/// 内置的四条 Claude 路由之外，再加一条 Claude 自定义路由、Gemini 的默认路由和一条 Gemini 命名路由；
/// 两个平台各有一个指向 mock 上游的账号。
async fn public_gateway(
    legacy_unprefixed: bool,
    policies: Vec<RequestApiKeyPolicy>,
) -> Option<PublicGateway> {
    let (manager, postgres) = test_account_manager().await?;
    let claude_upstream = MockUpstream::start(Reply::json(claude_reply(CLAUDE_MODEL))).await;
    let gemini_upstream = MockUpstream::start(Reply::json(
        serde_json::from_str(RECORDED_NONSTREAM_RESPONSE).unwrap(),
    ))
    .await;
    create_platform_pool(
        &postgres,
        "public-claude",
        &claude_upstream,
        Platform::Claude,
        &[],
    )
    .await;
    create_platform_pool(
        &postgres,
        "public-gemini",
        &gemini_upstream,
        Platform::Gemini,
        &[MODEL],
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let mut config = gateway_test_config();
    for prefix in ["/dfcache/team", "/gemini", "/gemini/team"] {
        let mut route = RouteConfig::new(prefix);
        route.cache_policy.cache_type = Some(PromptCacheStrategyType::NoCache);
        config.routes.routes.push(route);
    }
    config.request_api_key_policies = policies;
    let app = public_router_with_config(
        manager,
        recorder.clone(),
        config,
        Arc::new(ModelCapabilitiesCatalog::new()),
        legacy_unprefixed,
    );
    Some(PublicGateway {
        app,
        recorder,
        claude_upstream,
        gemini_upstream,
        postgres,
    })
}

async fn raw_get(app: Router, path: &str) -> (StatusCode, HeaderMap, Bytes) {
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(path)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = timeout(Duration::from_secs(6), app.oneshot(request))
        .await
        .expect("router headers deadline")
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = timeout(
        Duration::from_secs(6),
        axum::body::to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .expect("router body deadline")
    .unwrap();
    (status, headers, body)
}

async fn gemini_generate(app: &Router, prefix: &str) -> (StatusCode, HeaderMap, Value) {
    let (status, headers, body) = send(
        app.clone(),
        &gemini_call(prefix, MODEL),
        "application/json",
        RECORDED_NONSTREAM_REQUEST.as_bytes(),
    )
    .await;
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("{prefix}: {}", String::from_utf8_lossy(&body)));
    (status, headers, value)
}

async fn claude_generate(app: &Router, path: &str) -> (StatusCode, HeaderMap, Value) {
    let (status, headers, body) =
        send_claude(app.clone(), path, &claude_request(CLAUDE_MODEL)).await;
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("{path}: {}", String::from_utf8_lossy(&body)));
    (status, headers, value)
}

#[tokio::test]
async fn platform_prefixed_addresses_reach_the_matching_routes() {
    let Some(gateway) = public_gateway(false, Vec::new()).await else {
        return;
    };
    let app = &gateway.app;

    // Claude：默认路由、内置路由、自定义路由。用量记录里的入口是内部路径，路由统计的口径与升级前一致。
    let claude_addresses = [
        ("/claude/v1/messages", "/v1/messages"),
        ("/claude/cc/v1/messages", "/cc/v1/messages"),
        ("/claude/team/v1/messages", "/dfcache/team/v1/messages"),
    ];
    for (address, internal) in claude_addresses {
        let (status, headers, body) = claude_generate(app, address).await;
        assert_eq!(status, StatusCode::OK, "{address}: {body}");
        assert_eq!(body["type"], "message", "{address}");
        let usage =
            wait_for_usage_record(&gateway.recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(usage.platform, Platform::Claude, "{address}");
        assert_eq!(usage.endpoint, internal, "{address}");
    }
    let sent = gateway.claude_upstream.requests();
    assert_eq!(sent.len(), claude_addresses.len());
    assert!(
        sent.iter()
            .all(|request| request.uri.path() == "/v1/messages")
    );
    assert!(gateway.gemini_upstream.requests().is_empty());

    // Gemini：默认路由与命名路由；查询串里的 key 原样带到里面。
    for prefix in ["/gemini", "/gemini/team"] {
        let (status, headers, body) = gemini_generate(app, prefix).await;
        assert_eq!(status, StatusCode::OK, "{prefix}: {body}");
        assert!(body["candidates"].is_array(), "{prefix}: {body}");
        let usage =
            wait_for_usage_record(&gateway.recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(usage.platform, Platform::Gemini, "{prefix}");
        assert_eq!(
            usage.endpoint,
            format!("{prefix}/v1beta/models/{{model}}:generateContent")
        );
    }
    let sent = gateway.gemini_upstream.requests();
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|request| request.uri.path() == format!("/v1beta/models/{MODEL}:generateContent"))
    );
    assert_eq!(
        gateway.claude_upstream.requests().len(),
        claude_addresses.len()
    );

    // 模型列表按地址所在的平台应答。
    for path in [
        "/claude/v1/models",
        "/claude/cc/v1/models",
        "/claude/ha/v1/models",
        "/claude/na/v1/models",
        "/claude/team/v1/models",
    ] {
        let (status, body) = get(app.clone(), path, &[("x-api-key", DOWNSTREAM_KEY)]).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        claude_model_ids(&body);
    }
    for path in [
        format!("/gemini/v1/models?key={DOWNSTREAM_KEY}"),
        format!("/gemini/v1beta/models?key={DOWNSTREAM_KEY}"),
        format!("/gemini/team/v1/models?key={DOWNSTREAM_KEY}"),
    ] {
        let (status, body) = get(app.clone(), &path, &[]).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        gemini_model_names(&body);
    }
    // Claude Code 的连通性探测。
    for path in [
        "/claude/api/hello",
        "/claude/cc/api/hello",
        "/claude/team/api/hello",
    ] {
        let (status, _, _) = raw_get(app.clone(), path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
    gateway.postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn addresses_without_the_platform_prefix_are_rejected_without_dispatching() {
    let Some(gateway) = public_gateway(false, Vec::new()).await else {
        return;
    };
    let app = &gateway.app;

    // 升级前的 Claude 地址：404，Claude 的错误格式，提示新地址，并标记不要重试。
    for path in [
        "/v1/messages",
        "/cc/v1/messages",
        "/ha/v1/messages",
        "/dfcache/team/v1/messages",
    ] {
        let (status, headers, body) = claude_generate(app, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_claude_error(&body, path);
        assert_eq!(body["error"]["type"], "not_found_error", "{path}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("/claude/v1/messages"),
            "{path}: {body}"
        );
        assert_eq!(
            headers
                .get("x-should-retry")
                .map(|value| value.to_str().unwrap()),
            Some("false"),
            "{path}"
        );
    }
    // 没有平台前缀的 Gemini 协议地址：404，Gemini 的错误格式。
    for prefix in ["", "/cc", "/dfcache/team"] {
        let (status, _, body) = gemini_generate(app, prefix).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{prefix}");
        assert_gemini_error(&body, "NOT_FOUND", prefix);
    }
    // 模型列表、连通性探测和不认识的前缀同样不放行；平台前缀必须是完整的一段。
    for path in [
        "/v1/models",
        "/cc/v1/models",
        "/api/hello",
        "/cc/api/hello",
        "/",
        "/unknown/v1/messages",
        "/claudex/v1/models",
        "/claude-cc/v1/models",
        "/geminix/v1/models",
    ] {
        let (status, body) = get(app.clone(), path, &[("x-api-key", DOWNSTREAM_KEY)]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert_claude_error(&body, path);
    }

    // 平台前缀对、协议用错：按请求所用协议的格式返回 404。
    for path in ["/gemini/v1/messages", "/gemini/team/v1/messages"] {
        let (status, _, body) = claude_generate(app, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_claude_error(&body, path);
    }
    for prefix in ["/claude", "/claude/cc", "/claude/team"] {
        let (status, _, body) = gemini_generate(app, prefix).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{prefix}");
        assert_gemini_error(&body, "NOT_FOUND", prefix);
    }
    // 没有配的路由名。
    let (status, _, body) = claude_generate(app, "/claude/missing/v1/messages").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_claude_error(&body, "missing claude route");
    let (status, _, body) = gemini_generate(app, "/gemini/missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_gemini_error(&body, "NOT_FOUND", "missing gemini route");

    assert!(gateway.claude_upstream.requests().is_empty());
    assert!(gateway.gemini_upstream.requests().is_empty());
    gateway.postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn the_transition_switch_keeps_unprefixed_addresses_working_next_to_the_new_ones() {
    let Some(gateway) = public_gateway(true, Vec::new()).await else {
        return;
    };
    let app = &gateway.app;
    // 旧地址与新地址落到同一条路由，用量记录的入口相同。
    let addresses = [
        ("/v1/messages", "/v1/messages"),
        ("/claude/v1/messages", "/v1/messages"),
        ("/cc/v1/messages", "/cc/v1/messages"),
        ("/claude/cc/v1/messages", "/cc/v1/messages"),
        ("/dfcache/team/v1/messages", "/dfcache/team/v1/messages"),
        ("/claude/team/v1/messages", "/dfcache/team/v1/messages"),
    ];
    for (address, internal) in addresses {
        let (status, headers, body) = claude_generate(app, address).await;
        assert_eq!(status, StatusCode::OK, "{address}: {body}");
        let usage =
            wait_for_usage_record(&gateway.recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(usage.endpoint, internal, "{address}");
    }
    assert_eq!(gateway.claude_upstream.requests().len(), addresses.len());
    let (status, _, body) = gemini_generate(app, "/gemini/team").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(gateway.gemini_upstream.requests().len(), 1);

    // 开关只放行旧地址，不改变路由本身：Claude 路由仍然不接 Gemini 协议，不认识的前缀仍然是 404。
    let (status, _, body) = gemini_generate(app, "/cc").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_gemini_error(
        &body,
        "NOT_FOUND",
        "gemini protocol on legacy claude address",
    );
    let (status, _, body) = claude_generate(app, "/unknown/v1/messages").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_claude_error(&body, "unknown prefix");
    assert_eq!(gateway.claude_upstream.requests().len(), addresses.len());
    assert_eq!(gateway.gemini_upstream.requests().len(), 1);
    gateway.postgres.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn key_allowed_routes_keep_matching_route_keys_behind_public_addresses() {
    // 密钥的允许路由存的是路由键（升级前的写法），不用改写：对外地址换算成内部路径后再判断。
    let policy = RequestApiKeyPolicy {
        api_key: DOWNSTREAM_KEY.into(),
        allowed_routes: vec!["/cc".into(), "/gemini/team".into()],
        name: String::new(),
        enabled: true,
        request_admission: None,
        usage_limits: Vec::new(),
    };
    let Some(gateway) = public_gateway(false, vec![policy]).await else {
        return;
    };
    let app = &gateway.app;
    let (status, _, body) = claude_generate(app, "/claude/cc/v1/messages").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for path in ["/claude/v1/messages", "/claude/team/v1/messages"] {
        let (status, _, body) = claude_generate(app, path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_claude_error(&body, path);
    }
    let (status, _, body) = gemini_generate(app, "/gemini/team").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = gemini_generate(app, "/gemini").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_gemini_error(&body, "PERMISSION_DENIED", "gemini default route");
    assert_eq!(gateway.claude_upstream.requests().len(), 1);
    assert_eq!(gateway.gemini_upstream.requests().len(), 1);
    gateway.postgres.drop_test_schema().await.unwrap();
}
