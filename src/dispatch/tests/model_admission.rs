//! 模型清单放行、全局与账号显式映射、模型列表的网关级验证：真实 Router、PostgreSQL、Redis 与本地 mock 上游，
//! 全程不访问真实上游。
//!
//! 规则：平台的模型清单不为空时只放行清单里的名字（按请求原名精确比对）；模型名只会被显式映射规则改写
//! （先全局、再账号）；账号能否承接看它最后发给上游的名字在不在自己的名单里。
use super::gemini_g4::{MockUpstream, Reply, send};
use super::platform_strategy_binding::{
    DOWNSTREAM_KEY, RECORDED_NONSTREAM_REQUEST, RECORDED_NONSTREAM_RESPONSE, UPSTREAM_KEY,
    gateway_test_config, router_with_config, send_claude,
};
use super::single_platform_routes::{
    assert_claude_error, assert_gemini_error, claude_model_ids, claude_reply, claude_request,
    gemini_call, gemini_model_names, get,
};
use super::*;
use crate::config::routes::{RouteConfig, RouteRule};
use crate::models::catalog::{MANUAL_SOURCE, ModelCapabilitiesCatalog, ModelCapabilityItem};
use crate::usage::UsageRecorder;
use axum::Router;
use serde_json::Value;

const CLAUDE_ROUTE: &str = "/claude/adm";
const GEMINI_ROUTE: &str = "/gemini/adm";

fn entry(platform: Platform, model: &str, listed: bool) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform,
        model: model.to_string(),
        listed,
        display_name: model.to_string(),
        description: None,
        max_input_tokens: Some(200_000),
        max_output_tokens: Some(8_192),
        supports_prompt_caching: None,
        supported_input_types: vec!["TEXT".to_string()],
        source: Some(MANUAL_SOURCE.to_string()),
    }
}

/// 两个平台的清单各换成给定的名字；`(名字, 是否列出)`。
fn catalog_with(claude: &[(&str, bool)], gemini: &[(&str, bool)]) -> Arc<ModelCapabilitiesCatalog> {
    let catalog = ModelCapabilitiesCatalog::new();
    for (platform, models) in [(Platform::Claude, claude), (Platform::Gemini, gemini)] {
        catalog.replace_models_for_platform(
            platform,
            models
                .iter()
                .map(|(model, listed)| entry(platform, model, *listed))
                .collect(),
        );
    }
    Arc::new(catalog)
}

fn route(prefix: &str) -> RouteConfig {
    let mut route = RouteConfig::new(prefix);
    route.cache_policy.cache_type = Some(PromptCacheStrategyType::NoCache);
    route
}

fn only_account(prefix: &str, account: &Account) -> RouteConfig {
    let mut route = route(prefix);
    route.account_rule = RouteRule {
        mode: RouteRuleMode::AllowList,
        rules: vec![account.id.to_string()],
    };
    route
}

struct AccountSpec<'a> {
    name: &'a str,
    platform: Platform,
    /// 非空时是白名单。
    models: &'a [&'a str],
    mode: ModelMappingMode,
    rules: &'a [(&'a str, &'a str)],
}

async fn create_account(
    postgres: &PostgresStore,
    upstream: &MockUpstream,
    spec: AccountSpec<'_>,
) -> Account {
    let mut request = create_pool_request(spec.name, 1, true);
    request.platform = spec.platform;
    request.base_url = upstream.base_url.clone();
    request.api_key = UPSTREAM_KEY.into();
    request.auth_type = match spec.platform {
        Platform::Gemini => AccountAuthType::XGoogApiKey,
        Platform::Claude => AccountAuthType::Bearer,
    };
    request.max_concurrent_requests = 4;
    if !spec.models.is_empty() {
        request.model_filter_mode = crate::common::contracts::models::ModelFilterMode::Allowlist;
        request.supported_models = spec.models.iter().map(|model| model.to_string()).collect();
    }
    request.model_mapping_mode = spec.mode;
    request.model_mapping_rules = spec
        .rules
        .iter()
        .map(|(source, target)| model_rule(source, target))
        .collect();
    request.pre_output_stream_retry_mode = StreamRetryMode::Enabled;
    postgres.create_account(request).await.unwrap()
}

fn global_mapping(rules: &[(&str, &str)]) -> crate::config::ModelMappingConfig {
    crate::config::ModelMappingConfig {
        enabled: true,
        rules: rules
            .iter()
            .map(|(source, target)| model_rule(source, target))
            .collect(),
    }
}

/// mock Claude 上游依次收到的请求体里的 `model`。
fn claude_models_sent(upstream: &MockUpstream) -> Vec<String> {
    upstream
        .requests()
        .iter()
        .map(|request| {
            serde_json::from_slice::<Value>(&request.body).unwrap()["model"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

/// mock Gemini 上游依次收到的请求地址。
fn gemini_paths_sent(upstream: &MockUpstream) -> Vec<String> {
    upstream
        .requests()
        .iter()
        .map(|request| request.uri.path().to_string())
        .collect()
}

async fn claude_call(app: &Router, model: &str) -> (StatusCode, HeaderMap, Value) {
    let (status, headers, body) = send_claude(
        app.clone(),
        &format!("{CLAUDE_ROUTE}/v1/messages"),
        &claude_request(model),
    )
    .await;
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("{model}: {}", String::from_utf8_lossy(&body)));
    (status, headers, value)
}

/// Claude 协议下被拒绝的请求：404 `not_found_error`，返回对应的用量记录。
async fn expect_claude_model_rejected(
    app: &Router,
    recorder: &UsageRecorder,
    model: &str,
) -> crate::usage::UsageRecord {
    let (status, _, body) = claude_call(app, model).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{model}: {body}");
    assert_claude_error(&body, model);
    assert_eq!(body["error"]["type"], "not_found_error", "{model}: {body}");
    let record = wait_for_usage_record(recorder, body["request_id"].as_str().unwrap()).await;
    assert_eq!(
        record.status,
        crate::usage::UsageRecordStatus::Error,
        "{model}"
    );
    assert_eq!(
        record.error_type.as_deref(),
        Some("model_not_found"),
        "{model}"
    );
    assert_eq!(record.model, model);
    assert!(
        record.external_attempts.is_empty(),
        "{model}: 不应尝试任何账号"
    );
    record
}

fn failure_reason(record: &crate::usage::UsageRecord) -> String {
    format!(
        "{} {}",
        record.error_message.as_deref().unwrap_or_default(),
        record.error_detail.as_deref().unwrap_or_default()
    )
}

/// 清单不为空：只有清单里的名字能进来，别的写法一律在选账号之前被拒绝；清单清空后全部放行。
#[tokio::test]
async fn platform_list_admits_exact_names_and_rejects_the_rest_before_any_account_is_tried() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = MockUpstream::start(Reply::json(claude_reply("upstream-model"))).await;
    // 账号自己不限制模型：被拒只可能来自平台清单。
    create_account(
        &postgres,
        &upstream,
        AccountSpec {
            name: "adm-open",
            platform: Platform::Claude,
            models: &[],
            mode: ModelMappingMode::PassthroughMapping,
            rules: &[],
        },
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let catalog = catalog_with(
        &[("claude-opus-5", true), ("claude-opus-5-thinking", false)],
        &[("gemini-4-carbon", true)],
    );
    let recorder = Arc::new(UsageRecorder::new(64));
    let mut config = gateway_test_config();
    config.routes.routes.push(route(CLAUDE_ROUTE));
    let app = router_with_config(manager, recorder.clone(), config, catalog.clone());

    // 清单里的名字：放行，原样发给上游（大小写也保留请求里的写法）。
    for model in ["claude-opus-5", "Claude-Opus-5", "claude-opus-5-thinking"] {
        let (status, headers, body) = claude_call(&app, model).await;
        assert_eq!(status, StatusCode::OK, "{model}: {body}");
        assert_eq!(body["model"], model);
        let record =
            wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(record.status, crate::usage::UsageRecordStatus::Success);
        assert_eq!(record.model, model);
        // 没有命中任何映射：不记解析结论。
        assert_eq!(record.upstream_model, None, "{model}");
        assert_eq!(record.model_resolution_source, None, "{model}");
    }
    assert_eq!(
        claude_models_sent(&upstream),
        vec!["claude-opus-5", "Claude-Opus-5", "claude-opus-5-thinking"]
    );

    // 清单外的名字，包括旧版会自动换成 claude-opus-5 的写法：404，不选账号，不打上游。
    for model in [
        "claude-opus-5[1m]",
        "claude-opus-5-20260101",
        "claude-opus-5-thinking[1m]",
        "opus",
        "opus-5",
        "anthropic/claude-opus-5",
        "claude-opus-5.0",
        "claude-opus-5-5",
        "claude-sonnet-5",
        "gemini-4-carbon",
    ] {
        let record = expect_claude_model_rejected(&app, &recorder, model).await;
        assert!(
            failure_reason(&record).contains("platform model list"),
            "{model}: {record:?}"
        );
        assert_eq!(
            record.model_resolution_source.as_deref(),
            Some("unsupported")
        );
        assert_eq!(record.upstream_model, None);
    }
    assert_eq!(upstream.requests().len(), 3, "被拒的请求不应到达上游");

    // 清空清单：平台不再限制模型，刚才被拒的名字照原样发给上游。
    catalog.replace_models_for_platform(Platform::Claude, Vec::new());
    for model in ["opus", "claude-opus-5[1m]", "anything-the-upstream-knows"] {
        let (status, _, body) = claude_call(&app, model).await;
        assert_eq!(status, StatusCode::OK, "{model}: {body}");
    }
    assert_eq!(
        claude_models_sent(&upstream)[3..],
        ["opus", "claude-opus-5[1m]", "anything-the-upstream-knows"]
    );
    postgres.drop_test_schema().await.unwrap();
}

/// 账号名单只有 opus-5-5、写了 `opus-5 -> opus-5-5`：opus-5 能调通并按 opus-5-5 发给上游，
/// 模型列表里也显示 opus-5；清单里有但没有账号能接的模型既不显示也调不通。
#[tokio::test]
async fn account_mapping_serves_the_pre_mapping_name_and_shows_it_in_the_model_list() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = MockUpstream::start(Reply::json(claude_reply("claude-opus-5-5"))).await;
    create_account(
        &postgres,
        &upstream,
        AccountSpec {
            name: "adm-mapped",
            platform: Platform::Claude,
            models: &["claude-opus-5-5"],
            mode: ModelMappingMode::PassthroughMapping,
            rules: &[("claude-opus-5", "claude-opus-5-5")],
        },
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let mut config = gateway_test_config();
    config.routes.routes.push(route(CLAUDE_ROUTE));
    let app = router_with_config(
        manager,
        recorder.clone(),
        config,
        catalog_with(
            &[
                ("claude-opus-5", true),
                ("claude-opus-5-5", true),
                ("claude-sonnet-5", true),
                ("claude-opus-5-thinking", true),
            ],
            &[],
        ),
    );
    let key = [("x-api-key", DOWNSTREAM_KEY)];

    let (status, body) = get(app.clone(), &format!("{CLAUDE_ROUTE}/v1/models"), &key).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        claude_model_ids(&body),
        vec!["claude-opus-5", "claude-opus-5-5"]
    );
    for (model, found) in [
        ("claude-opus-5", true),
        ("CLAUDE-OPUS-5", true),
        ("claude-opus-5-5", true),
        ("claude-sonnet-5", false),
        ("claude-opus-5-thinking", false),
        ("opus", false),
    ] {
        let (status, body) = get(
            app.clone(),
            &format!("{CLAUDE_ROUTE}/v1/models/{model}"),
            &key,
        )
        .await;
        if found {
            assert_eq!(status, StatusCode::OK, "{model}: {body}");
            assert_eq!(body["id"], model.to_ascii_lowercase());
        } else {
            assert_eq!(status, StatusCode::NOT_FOUND, "{model}: {body}");
            assert_claude_error(&body, model);
        }
    }

    // opus-5：对外仍叫 opus-5，发给上游的是 opus-5-5。
    let (status, headers, body) = claude_call(&app, "claude-opus-5").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["model"], "claude-opus-5");
    let record = wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
    assert_eq!(record.model, "claude-opus-5");
    assert_eq!(
        record.external_outbound_model.as_deref(),
        Some("claude-opus-5-5")
    );
    let (status, _, body) = claude_call(&app, "claude-opus-5-5").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        claude_models_sent(&upstream),
        vec!["claude-opus-5-5", "claude-opus-5-5"]
    );

    // 清单里有、但没有账号能接：过了清单，在账号这一层被拒。
    for model in ["claude-sonnet-5", "claude-opus-5-thinking"] {
        let record = expect_claude_model_rejected(&app, &recorder, model).await;
        assert!(
            failure_reason(&record).contains("route or account rules"),
            "{model}: {record:?}"
        );
    }
    assert_eq!(upstream.requests().len(), 2);
    postgres.drop_test_schema().await.unwrap();
}

/// 没有映射规则时，账号名单里的名字和请求里的名字必须一模一样。
#[tokio::test]
async fn without_a_mapping_rule_the_account_only_takes_the_names_in_its_own_list() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream =
        MockUpstream::start(Reply::json(claude_reply("claude-haiku-4-5-20251001"))).await;
    create_account(
        &postgres,
        &upstream,
        AccountSpec {
            name: "adm-dated",
            platform: Platform::Claude,
            models: &["claude-haiku-4-5-20251001"],
            mode: ModelMappingMode::PassthroughMapping,
            rules: &[],
        },
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let mut config = gateway_test_config();
    config.routes.routes.push(route(CLAUDE_ROUTE));
    // 用默认的内置模型表：带日期和不带日期的 haiku-4-5 都在清单里。
    let app = router_with_config(
        manager,
        recorder.clone(),
        config,
        Arc::new(ModelCapabilitiesCatalog::new()),
    );

    let (status, body) = get(
        app.clone(),
        &format!("{CLAUDE_ROUTE}/v1/models"),
        &[("x-api-key", DOWNSTREAM_KEY)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(claude_model_ids(&body), vec!["claude-haiku-4-5-20251001"]);

    let (status, _, body) = claude_call(&app, "claude-haiku-4-5-20251001").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 不带日期的写法在清单里，但这个账号的名单里没有它，也没有映射规则：不会自动换成带日期的。
    let record = expect_claude_model_rejected(&app, &recorder, "claude-haiku-4-5").await;
    assert!(
        failure_reason(&record).contains("route or account rules"),
        "{record:?}"
    );
    assert_eq!(
        claude_models_sent(&upstream),
        vec!["claude-haiku-4-5-20251001"]
    );
    postgres.drop_test_schema().await.unwrap();
}

/// 全局映射 `opus-5 -> Opus-5-5`：跟随全局映射的账号按映射目标外发（保留规则里的大小写），
/// 不跟随的账号仍按请求原名外发；映射目标本身不在清单里，直接请求它会被拒。
#[tokio::test]
async fn global_mapping_rewrites_the_outbound_model_for_accounts_that_follow_it() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let follow_upstream = MockUpstream::start(Reply::json(claude_reply("claude-opus-5-5"))).await;
    let keep_upstream = MockUpstream::start(Reply::json(claude_reply("claude-opus-5"))).await;
    let follows = create_account(
        &postgres,
        &follow_upstream,
        AccountSpec {
            name: "adm-follows-global",
            platform: Platform::Claude,
            models: &["claude-opus-5-5"],
            mode: ModelMappingMode::ProcessedMapping,
            rules: &[],
        },
    )
    .await;
    let keeps = create_account(
        &postgres,
        &keep_upstream,
        AccountSpec {
            name: "adm-keeps-original",
            platform: Platform::Claude,
            models: &["claude-opus-5"],
            mode: ModelMappingMode::Passthrough,
            rules: &[],
        },
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let mut config = gateway_test_config();
    config.model_mapping = global_mapping(&[("claude-opus-5", "Claude-Opus-5-5")]);
    config.routes.routes.extend([
        only_account("/claude/adm-follow", &follows),
        only_account("/claude/adm-keep", &keeps),
        route(CLAUDE_ROUTE),
    ]);
    let app = router_with_config(
        manager,
        recorder.clone(),
        config,
        catalog_with(&[("claude-opus-5", true)], &[]),
    );
    let key = [("x-api-key", DOWNSTREAM_KEY)];

    for (prefix, upstream, outbound) in [
        ("/claude/adm-follow", &follow_upstream, "Claude-Opus-5-5"),
        ("/claude/adm-keep", &keep_upstream, "claude-opus-5"),
    ] {
        let (status, body) = get(app.clone(), &format!("{prefix}/v1/models"), &key).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(claude_model_ids(&body), vec!["claude-opus-5"], "{prefix}");

        let (status, headers, body) = send_claude(
            app.clone(),
            &format!("{prefix}/v1/messages"),
            &claude_request("claude-opus-5"),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{prefix}: {}",
            String::from_utf8_lossy(&body)
        );
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["model"], "claude-opus-5", "对外的模型名不变");
        assert_eq!(claude_models_sent(upstream), vec![outbound], "{prefix}");
        let record =
            wait_for_usage_record(&recorder, headers["request-id"].to_str().unwrap()).await;
        assert_eq!(record.model, "claude-opus-5");
        assert_eq!(record.upstream_model.as_deref(), Some("Claude-Opus-5-5"));
        assert_eq!(record.model_resolution_source.as_deref(), Some("mapping"));
        assert_eq!(
            record.model_resolution_note.as_deref(),
            Some("claude-opus-5 -> Claude-Opus-5-5")
        );
        assert_eq!(record.external_outbound_model.as_deref(), Some(outbound));
    }

    // 映射目标不在清单里：直接请求它过不了清单，哪怕有账号能接。
    let record = expect_claude_model_rejected(&app, &recorder, "claude-opus-5-5").await;
    assert!(
        failure_reason(&record).contains("platform model list"),
        "{record:?}"
    );
    assert_eq!(follow_upstream.requests().len(), 1);
    assert_eq!(keep_upstream.requests().len(), 1);
    postgres.drop_test_schema().await.unwrap();
}

/// 清单为空：平台不限制模型；模型列表改成账号和映射里明确写出来、且确实有账号能接的名字。
#[tokio::test]
async fn empty_platform_list_admits_everything_and_lists_what_accounts_declare() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = MockUpstream::start(Reply::json(claude_reply("claude-opus-5-5"))).await;
    create_account(
        &postgres,
        &upstream,
        AccountSpec {
            name: "adm-declares",
            platform: Platform::Claude,
            models: &["claude-opus-5-5", "provider-custom"],
            mode: ModelMappingMode::PassthroughMapping,
            rules: &[("opus", "claude-opus-5-5"), ("dangling", "not-in-the-list")],
        },
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let mut config = gateway_test_config();
    config.routes.routes.push(route(CLAUDE_ROUTE));
    let app = router_with_config(manager, recorder.clone(), config, catalog_with(&[], &[]));
    let key = [("x-api-key", DOWNSTREAM_KEY)];

    let (status, body) = get(app.clone(), &format!("{CLAUDE_ROUTE}/v1/models"), &key).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        claude_model_ids(&body),
        vec!["claude-opus-5-5", "opus", "provider-custom"]
    );
    // 内置模型表里有的名字带上内置的显示名，其余只有名字。
    let listed = body["data"].as_array().unwrap();
    assert_eq!(listed[0]["display_name"], "Claude Opus 5.5");
    assert_eq!(listed[2]["display_name"], "provider-custom");
    let (status, body) = get(app.clone(), &format!("{CLAUDE_ROUTE}/v1/models/opus"), &key).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for (model, outbound) in [
        ("opus", "claude-opus-5-5"),
        ("provider-custom", "provider-custom"),
        ("claude-opus-5-5", "claude-opus-5-5"),
    ] {
        let (status, _, body) = claude_call(&app, model).await;
        assert_eq!(status, StatusCode::OK, "{model}: {body}");
        assert_eq!(body["model"], model);
        assert_eq!(claude_models_sent(&upstream).last().unwrap(), outbound);
    }
    // 平台放行了，但这个账号接不了：拒绝发生在账号这一层。
    for model in ["claude-sonnet-5", "dangling", "claude-opus-5-5-thinking"] {
        let record = expect_claude_model_rejected(&app, &recorder, model).await;
        assert!(
            failure_reason(&record).contains("route or account rules"),
            "{model}: {record:?}"
        );
        assert_eq!(record.model_resolution_source, None, "{model}");
    }
    assert_eq!(upstream.requests().len(), 3);
    postgres.drop_test_schema().await.unwrap();
}

/// Gemini 走同一套规则：清单放行、账号映射、模型列表；拒绝按 Gemini 协议返回。
#[tokio::test]
async fn gemini_platform_list_and_account_mapping_follow_the_same_rules() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let upstream = MockUpstream::start(Reply::json(
        serde_json::from_str(RECORDED_NONSTREAM_RESPONSE).unwrap(),
    ))
    .await;
    create_account(
        &postgres,
        &upstream,
        AccountSpec {
            name: "adm-gemini",
            platform: Platform::Gemini,
            models: &["gemini-4-carbon"],
            mode: ModelMappingMode::PassthroughMapping,
            rules: &[("gemini-4-neon", "gemini-4-carbon")],
        },
    )
    .await;
    manager.invalidate_static_pool_snapshot();
    let recorder = Arc::new(UsageRecorder::new(64));
    let mut config = gateway_test_config();
    config.routes.routes.push(route(GEMINI_ROUTE));
    let catalog = catalog_with(
        &[],
        &[
            ("gemini-4-neon", true),
            ("gemini-4-carbon", true),
            ("gemini-4-hydrogen", true),
        ],
    );
    let app = router_with_config(manager, recorder.clone(), config, catalog.clone());
    let models_path = format!("{GEMINI_ROUTE}/v1beta/models?key={DOWNSTREAM_KEY}");

    let (status, body) = get(app.clone(), &models_path, &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut names = gemini_model_names(&body);
    names.sort();
    assert_eq!(
        names,
        vec!["models/gemini-4-carbon", "models/gemini-4-neon"]
    );

    let call = |model: &'static str| {
        let app = app.clone();
        async move {
            send(
                app,
                &gemini_call(GEMINI_ROUTE, model),
                "application/json",
                RECORDED_NONSTREAM_REQUEST.as_bytes(),
            )
            .await
        }
    };
    // neon 经账号映射发成 carbon；carbon 原样。
    for model in ["gemini-4-neon", "gemini-4-carbon"] {
        let (status, _, body) = call(model).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{model}: {}",
            String::from_utf8_lossy(&body)
        );
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["modelVersion"], model, "对外的模型名不变");
    }
    assert_eq!(
        gemini_paths_sent(&upstream),
        vec![
            "/v1beta/models/gemini-4-carbon:generateContent",
            "/v1beta/models/gemini-4-carbon:generateContent"
        ]
    );
    // hydrogen 在清单里但账号接不了；后两个不在清单里。都是 Gemini 协议的 404，不打上游。
    for model in [
        "gemini-4-hydrogen",
        "gemini-4-carbon-001",
        "gemini-9-unknown",
    ] {
        let (status, _, body) = call(model).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{model}");
        assert_gemini_error(&serde_json::from_slice(&body).unwrap(), "NOT_FOUND", model);
    }
    assert_eq!(upstream.requests().len(), 2);

    // 清空 Gemini 清单：列表改成账号声明的名字（名单里的 carbon、映射来源 neon）。
    catalog.replace_models_for_platform(Platform::Gemini, Vec::new());
    let (status, body) = get(app.clone(), &models_path, &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut names = gemini_model_names(&body);
    names.sort();
    assert_eq!(
        names,
        vec!["models/gemini-4-carbon", "models/gemini-4-neon"]
    );
    postgres.drop_test_schema().await.unwrap();
}
