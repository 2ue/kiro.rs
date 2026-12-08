use super::{GeminiIngress, errors, ingress};
use crate::common::contracts::ingress::IngressAction;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use serde_json::json;

fn uri(value: &str) -> Uri {
    value.parse().unwrap()
}

fn headers(items: &[(&'static str, &str)]) -> HeaderMap {
    let mut result = HeaderMap::new();
    for (name, value) in items {
        result.insert(*name, HeaderValue::from_str(value).unwrap());
    }
    result
}

#[test]
fn routes_keep_post_model_action_dynamic_and_cover_all_prefix_shapes() {
    let ingress = GeminiIngress;
    let routes = ingress.routes();
    assert_eq!(routes.len(), 6);
    assert!(
        routes
            .iter()
            .filter(|route| route.method == Method::POST)
            .all(|route| route.action.is_none())
    );
    // Gemini 路由在 /gemini 命名空间下；其它平台命名空间下的前缀也识别，是为了让发错地址的 Gemini 协议请求
    // 按 Gemini 的格式得到 404。
    for prefix in [
        "/gemini",
        "/gemini/r1",
        "/gemini/cc",
        "/claude",
        "/claude/cc",
        "/claude/ha",
        "/claude/na",
        "/claude/r1",
    ] {
        let path = format!("{prefix}/v1beta/models/gemini-2.5-flash:generateContent");
        let endpoint = ingress
            .resolve_endpoint(&Method::POST, &uri(&path))
            .unwrap();
        assert_eq!(endpoint.route_prefix, prefix);
        assert_eq!(endpoint.version, ingress::GeminiVersion::V1Beta);
        assert_eq!(endpoint.action, IngressAction::Generate);
        assert_eq!(
            endpoint.requested_model.as_deref(),
            Some("gemini-2.5-flash")
        );
    }
}

#[test]
fn gemini_routes_live_in_the_gemini_namespace() {
    use crate::platform::Platform;
    assert_eq!(
        crate::config::routes::platform_route_namespace(Platform::Gemini),
        "/gemini"
    );
    let ingress = GeminiIngress;
    for (path, prefix, version) in [
        (
            "/gemini/v1beta/models/gemini-2.5-flash:generateContent",
            "/gemini",
            ingress::GeminiVersion::V1Beta,
        ),
        (
            "/gemini/v1/models/gemini-2.5-flash:generateContent",
            "/gemini",
            ingress::GeminiVersion::V1,
        ),
        (
            "/gemini/cc/v1beta/models/gemini-2.5-flash:generateContent",
            "/gemini/cc",
            ingress::GeminiVersion::V1Beta,
        ),
        (
            "/gemini/team-a.b_c/v1/models/gemini-2.5-flash:generateContent",
            "/gemini/team-a.b_c",
            ingress::GeminiVersion::V1,
        ),
    ] {
        let endpoint = ingress.resolve_endpoint(&Method::POST, &uri(path)).unwrap();
        assert_eq!(endpoint.route_prefix, prefix, "{path}");
        assert_eq!(endpoint.version, version, "{path}");
        assert_eq!(endpoint.action, IngressAction::Generate);
        assert_eq!(
            endpoint.requested_model.as_deref(),
            Some("gemini-2.5-flash")
        );
        assert_eq!(
            endpoint.endpoint_label,
            format!(
                "{prefix}/{}/models/{{model}}:generateContent",
                version.as_str()
            )
        );
    }
    let list = ingress
        .resolve_endpoint(&Method::GET, &uri("/gemini/v1beta/models?pageSize=10"))
        .unwrap();
    assert_eq!(list.route_prefix, "/gemini");
    assert_eq!(list.action, IngressAction::ListModels);
    let model = ingress
        .resolve_endpoint(
            &Method::GET,
            &uri("/gemini/team/v1/models/gemini-2.5-flash"),
        )
        .unwrap();
    assert_eq!(model.route_prefix, "/gemini/team");
    assert_eq!(model.action, IngressAction::GetModel);
    // 只有命名空间或路由名、没有接口路径，或者命名空间不是完整的一段：都不是 Gemini 的接口。
    for path in [
        "/gemini",
        "/gemini/",
        "/gemini/v1",
        "/gemini/v1beta",
        "/gemini/team",
        "/gemini/team/",
        "/gemini//v1beta/models",
        "/gemini/../v1beta/models",
        "/gemini/team/x/v1beta/models",
        "/geminix/v1beta/models",
    ] {
        assert_eq!(
            ingress
                .resolve_endpoint(&Method::GET, &uri(path))
                .unwrap_err()
                .status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    // 命名空间下：协议专属路径始终归 Gemini，共用路径看路由平台（分发器对命名空间下的地址固定传 Gemini），
    // Claude 协议路径不接。
    for (method, path) in [
        (Method::GET, "/gemini/v1beta/models"),
        (Method::GET, "/gemini/cc/v1beta/models/foo"),
        (Method::POST, "/gemini/v1/models/foo:generateContent"),
        (Method::POST, "/gemini/team/v1beta/models/foo:countTokens"),
    ] {
        for route_is_gemini in [true, false] {
            assert!(
                ingress::owns_request(&method, &uri(path), route_is_gemini),
                "{method} {path}"
            );
        }
    }
    for path in ["/gemini/v1/models", "/gemini/team/v1/models/foo"] {
        assert!(ingress::owns_request(&Method::GET, &uri(path), true));
        assert!(!ingress::owns_request(&Method::GET, &uri(path), false));
    }
    for (method, path) in [
        (Method::POST, "/gemini/v1/messages"),
        (Method::POST, "/gemini/cc/v1/messages/count_tokens"),
        (Method::GET, "/gemini/cc/api/hello"),
    ] {
        assert!(
            !ingress::owns_request(&method, &uri(path), true),
            "{method} {path}"
        );
    }
}

#[test]
fn dynamic_actions_and_stream_query_are_exact() {
    let ingress = GeminiIngress;
    let cases = [
        ("generateContent", IngressAction::Generate, false),
        ("streamGenerateContent", IngressAction::Generate, true),
        ("countTokens", IngressAction::CountTokens, false),
    ];
    for (action, expected, stream) in cases {
        let endpoint = ingress
            .resolve_endpoint(
                &Method::POST,
                &uri(&format!("/gemini/v1/models/models%2Ffoo:{action}?alt=sse")),
            )
            .unwrap();
        assert_eq!(endpoint.action, expected);
        assert_eq!(endpoint.requested_model.as_deref(), Some("foo"));
        assert_eq!(endpoint.stream, stream);
        assert_eq!(endpoint.downstream_sse, stream);
    }
    let json_mode = ingress
        .resolve_endpoint(
            &Method::POST,
            &uri("/gemini/v1/models/foo:streamGenerateContent?alt=json"),
        )
        .unwrap();
    assert!(!json_mode.downstream_sse);
}

#[test]
fn get_models_and_model_use_distinct_actions() {
    let ingress = GeminiIngress;
    let list = ingress
        .resolve_endpoint(&Method::GET, &uri("/gemini/cc/v1beta/models?pageSize=10"))
        .unwrap();
    assert_eq!(list.action, IngressAction::ListModels);
    assert!(list.requested_model.is_none());
    let model = ingress
        .resolve_endpoint(
            &Method::GET,
            &uri("/gemini/cc/v1beta/models/gemini-2.5-flash"),
        )
        .unwrap();
    assert_eq!(model.action, IngressAction::GetModel);
    assert_eq!(model.requested_model.as_deref(), Some("gemini-2.5-flash"));
    for (path, version) in [
        ("/gemini/v1beta/models", "v1beta"),
        ("/gemini/v1/models", "v1"),
        ("/gemini/team/v1beta/models", "v1beta"),
        ("/gemini/team/v1/models", "v1"),
    ] {
        assert_eq!(
            ingress
                .resolve_endpoint(&Method::GET, &uri(path))
                .unwrap()
                .version
                .as_str(),
            version,
            "{path}"
        );
    }
}

#[test]
fn path_errors_are_fixed_and_single_decode() {
    let ingress = GeminiIngress;
    for path in [
        "/gemini/v1/models/foo:embedContent",
        "/gemini/v1/models/foo",
        "/gemini/v1/models/foo:GenerateContent",
    ] {
        assert_eq!(
            ingress
                .resolve_endpoint(&Method::POST, &uri(path))
                .unwrap_err()
                .status,
            StatusCode::NOT_FOUND
        );
    }
    for path in [
        "/gemini/v1/models/:generateContent",
        "/gemini/v1/models/models%2F:generateContent",
        "/gemini/v1/models/%FF:generateContent",
    ] {
        assert_eq!(
            ingress
                .resolve_endpoint(&Method::POST, &uri(path))
                .unwrap_err()
                .status,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        ingress
            .resolve_endpoint(
                &Method::POST,
                &uri("/gemini/v1/models/tunedModels%2Ffoo:generateContent")
            )
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    // The first decode yields a literal %2F; no second decode turns it into a slash.
    let endpoint = ingress
        .resolve_endpoint(
            &Method::POST,
            &uri("/gemini/v1/models/models%252Ffoo:generateContent"),
        )
        .unwrap();
    assert_eq!(endpoint.requested_model.as_deref(), Some("models%2Ffoo"));
}

#[test]
fn shared_model_paths_belong_to_the_route_platform_not_to_credentials() {
    // 模型列表 / 模型详情两个协议共用路径：只有路由绑定 Gemini 时才归 Gemini，
    // 查询串里带不带 key 不影响归属。
    for path in [
        "/gemini/v1/models",
        "/gemini/v1/models?key=",
        "/gemini/v1/models?key=value",
        "/gemini/v1/models/foo",
        "/gemini/cc/v1/models",
        "/gemini/team/v1/models/foo",
    ] {
        assert!(
            ingress::owns_request(&Method::GET, &uri(path), true),
            "{path}"
        );
        assert!(
            !ingress::owns_request(&Method::GET, &uri(path), false),
            "{path}"
        );
    }
    // 协议专属路径不看路由平台，始终按 Gemini 协议应答（包括入口未开时的 404）。
    for (method, path) in [
        (Method::GET, "/gemini/v1beta/models"),
        (Method::GET, "/gemini/ha/v1beta/models/foo"),
        (Method::POST, "/gemini/v1/models/foo:generateContent"),
        (Method::POST, "/gemini/team/v1beta/models/foo:countTokens"),
    ] {
        for route_is_gemini in [true, false] {
            assert!(
                ingress::owns_request(&method, &uri(path), route_is_gemini),
                "{method} {path}"
            );
        }
    }
    // Claude 协议路径、不在任何平台命名空间里的地址：即使路由是 Gemini 也不接。
    for (method, path) in [
        (Method::POST, "/gemini/v1/messages"),
        (Method::POST, "/gemini/cc/v1/messages/count_tokens"),
        (Method::POST, "/claude/cc/v1/messages"),
        (Method::GET, "/unknown/v1/models"),
        (Method::GET, "/v1/models"),
        (Method::GET, "/v1beta/models"),
        (Method::POST, "/v1beta/models/foo:generateContent"),
        (Method::GET, "/cc/v1beta/models"),
        (Method::GET, "/dfcache/team/v1beta/models"),
    ] {
        assert!(
            !ingress::owns_request(&method, &uri(path), true),
            "{method} {path}"
        );
    }
    // DownstreamProtocol 入口：只有路由平台恰好是 Gemini 才算。
    use crate::platform::{Platform, ingress::DownstreamProtocol};
    let protocol = GeminiIngress;
    assert!(protocol.owns_request(
        &Method::GET,
        &uri("/gemini/v1/models"),
        Some(Platform::Gemini)
    ));
    for other in [Some(Platform::Claude), None] {
        assert!(!protocol.owns_request(&Method::GET, &uri("/gemini/v1/models?key=value"), other));
    }
}

#[test]
fn key_priority_preserves_empty_high_priority_and_duplicate_query_first() {
    let ingress = GeminiIngress;
    let mut marked = HeaderMap::new();
    marked.insert("x-goog-api-key", HeaderValue::from_static(""));
    marked.insert("authorization", HeaderValue::from_static("Bearer bearer"));
    assert_eq!(
        ingress
            .extract_downstream_key(&marked, &uri("/gemini/v1/models?key=query"))
            .as_deref(),
        Some("")
    );
    let mut bearer = HeaderMap::new();
    bearer.insert("authorization", HeaderValue::from_static("Bearer bearer"));
    assert_eq!(
        ingress
            .extract_downstream_key(&bearer, &uri("/gemini/v1/models?key=query"))
            .as_deref(),
        Some("bearer")
    );
    let empty = headers(&[("x-goog-api-key", "")]);
    assert_eq!(
        ingress
            .extract_downstream_key(&empty, &uri("/gemini/v1/models?key=first&key=second"))
            .as_deref(),
        Some("")
    );
    assert_eq!(
        ingress
            .extract_downstream_key(
                &HeaderMap::new(),
                &uri("/gemini/v1/models?key=first&key=second")
            )
            .as_deref(),
        Some("first")
    );
    let non_bearer = headers(&[("authorization", "Basic abc")]);
    assert_eq!(
        ingress
            .extract_downstream_key(&non_bearer, &uri("/gemini/v1/models?key=query"))
            .as_deref(),
        Some("query")
    );
}

#[test]
fn errors_have_google_shape_fixed_headers_and_no_internal_words() {
    let error = crate::common::contracts::errors::PublicError {
        status: StatusCode::TOO_MANY_REQUESTS,
        error_type: "rate_limit".into(),
        message: "Too many requests right now. Please try again shortly.".into(),
        headers: vec![("retry-after", "3".into())],
    };
    let response = errors::render_error(&error, "req-g2");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["x-error-id"], "req-g2");
    assert_eq!(response.headers()["x-request-id"], "req-g2");
    assert_eq!(response.headers()["x-should-retry"], "false");
    assert_eq!(response.headers()["retry-after"], "3");
    let body = errors::render_error_value(
        StatusCode::NOT_FOUND,
        "The requested model is not available on this endpoint.",
        "r1",
    );
    assert_eq!(body["error"]["code"], 404);
    assert_eq!(body["error"]["status"], "NOT_FOUND");
    assert!(body.to_string().find("scheduler").is_none());
    assert!(body.to_string().find("pool").is_none());
    assert_eq!(
        errors::render_stream_array_tail(&error, Some("r1"), true).as_ref()[0],
        b','
    );
}

#[test]
fn renderer_uses_public_error_not_upstream_text() {
    let value = errors::render_error_value(
        StatusCode::SERVICE_UNAVAILABLE,
        "The request could not be completed. Please try again.",
        "rid",
    );
    assert_eq!(
        value["error"]["message"],
        "The request could not be completed. Please try again. (error id: rid)"
    );
    assert_eq!(json!(value)["error"]["code"], 503);
}

#[test]
fn malformed_percent_utf8_and_tuned_prefix_cannot_pass_as_valid_models() {
    for path in [
        "/gemini/v1/models/%:generateContent",
        "/gemini/v1/models/%2:generateContent",
        "/gemini/v1/models/%GG:generateContent",
        "/gemini/v1/models/%C3%28:generateContent",
        "/gemini/v1/models/%00:generateContent",
        "/gemini/v1/models/%20:generateContent",
    ] {
        assert_eq!(
            ingress::resolve_endpoint(&Method::POST, &uri(path))
                .unwrap_err()
                .status,
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    for path in [
        "/gemini/v1/models/tunedModels%2Fsecret:generateContent",
        "/gemini/v1/models/models%2FtunedModels%2Fsecret:generateContent",
        "/gemini/v1beta/tunedModels/secret:generateContent",
    ] {
        assert_eq!(
            ingress::resolve_endpoint(&Method::POST, &uri(path))
                .unwrap_err()
                .status,
            StatusCode::NOT_FOUND
        );
    }
    let endpoint = ingress::resolve_endpoint(
        &Method::POST,
        &uri("/gemini/cc/v1beta/models/vendor%3Amodel:streamGenerateContent?key=secret&alt=sse"),
    )
    .unwrap();
    assert_eq!(endpoint.requested_model.as_deref(), Some("vendor:model"));
    assert_eq!(
        endpoint.endpoint_label,
        "/gemini/cc/v1beta/models/{model}:streamGenerateContent"
    );
    assert!(!endpoint.endpoint_label.contains("secret"));
    assert!(!endpoint.endpoint_label.contains("vendor"));
}

#[test]
fn exact_versions_prefixes_and_no_unrequested_endpoint_mounts() {
    for path in [
        "/gemini/v1beta2/models/foo:generateContent",
        "/gemini/V1/models/foo:generateContent",
        "/gemini/cc/v1beta2/models/foo:generateContent",
        // 不在任何平台命名空间里：不带平台的旧地址、只是长得像平台的第一段。
        "/v1/models/foo:generateContent",
        "/v1beta/models/foo:generateContent",
        "/cc/v1/models/foo:generateContent",
        "/dfcache/team/v1/models/foo:generateContent",
        "/geminix/v1/models/foo:generateContent",
        "/gemini-extra/v1/models/foo:generateContent",
        "/other/v1/models/foo:generateContent",
        "/gemini//v1/models/foo:generateContent",
        "/gemini/a/b/v1/models/foo:generateContent",
        "/gemini/api/hello",
        "/gemini/v1beta/files",
        "/gemini/v1beta/cachedContents",
    ] {
        assert_eq!(
            ingress::resolve_endpoint(&Method::POST, &uri(path))
                .unwrap_err()
                .status,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        ingress::resolve_endpoint(&Method::PUT, &uri("/gemini/v1beta/models/foo"))
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    let endpoint = ingress::resolve_endpoint(
        &Method::POST,
        &uri("/gemini/v1/models/claude-sonnet:generateContent"),
    )
    .unwrap();
    assert_eq!(endpoint.requested_model.as_deref(), Some("claude-sonnet"));
    assert_eq!(endpoint.action, IngressAction::Generate);
}

#[test]
fn invalid_and_empty_first_auth_value_never_fall_through() {
    let mut invalid = HeaderMap::new();
    invalid.insert("x-goog-api-key", HeaderValue::from_bytes(&[0xff]).unwrap());
    invalid.insert(
        "authorization",
        HeaderValue::from_static("Bearer lower-key"),
    );
    assert_eq!(
        ingress::extract_downstream_key(&invalid, &uri("/gemini/v1/models?key=query")).as_deref(),
        Some("")
    );
    for authorization in ["Bearer", "bearer ", "Bearer bad key"] {
        let headers = headers(&[("authorization", authorization)]);
        assert_eq!(
            ingress::extract_downstream_key(&headers, &uri("/gemini/v1/models?key=query"))
                .as_deref(),
            Some("")
        );
    }
    for query in [
        "key=&key=lower",
        "key=%FF&key=lower",
        "key=%GG&key=lower",
        "%6Bey=%FF&key=lower",
    ] {
        let uri = uri(&format!("/gemini/v1/models?{query}"));
        assert_eq!(
            ingress::extract_downstream_key(&HeaderMap::new(), &uri).as_deref(),
            Some("")
        );
    }
    assert_eq!(
        ingress::extract_downstream_key(
            &HeaderMap::new(),
            &uri("/gemini/v1/models?%6Bey=one%2Btwo+three")
        )
        .as_deref(),
        Some("one+two three")
    );
}

#[tokio::test]
async fn error_status_table_and_protocol_headers_are_authoritative() {
    use crate::platform::errors::DownstreamErrorRenderer;
    let renderer = errors::GeminiDownstreamErrorRenderer;
    for (status, word) in [
        (400, "INVALID_ARGUMENT"),
        (401, "UNAUTHENTICATED"),
        (403, "PERMISSION_DENIED"),
        (404, "NOT_FOUND"),
        (429, "RESOURCE_EXHAUSTED"),
        (413, "RESOURCE_EXHAUSTED"),
        (415, "INVALID_ARGUMENT"),
        (503, "UNAVAILABLE"),
        (500, "INTERNAL"),
    ] {
        let error = crate::common::contracts::errors::PublicError {
            status: StatusCode::from_u16(status).unwrap(),
            error_type: "internal_tag_not_for_clients".into(),
            message: "Public fixed text".into(),
            headers: vec![
                ("x-error-id", "wrong-id".into()),
                ("x-should-retry", "true".into()),
                ("x-internal-tag", "secret".into()),
            ],
        };
        let error = renderer.prepare_public_error(error, "wrong-id", "request-fixed");
        let response = renderer.render(&error, "request-fixed");
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(response.headers()["request-id"], "request-fixed");
        assert_eq!(response.headers()["x-request-id"], "request-fixed");
        assert_eq!(response.headers()["x-error-id"], "request-fixed");
        assert!(!response.headers().contains_key("x-internal-tag"));
        assert_eq!(
            response
                .headers()
                .get("x-should-retry")
                .map(|v| v.to_str().unwrap()),
            (status < 500).then_some("false")
        );
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            body,
            json!({"error":{"code":status,"message":"Public fixed text (error id: request-fixed)","status":word}})
        );
        let stream = renderer.render_stream_event(&error, Some("request-fixed"));
        assert!(stream.starts_with(b"data: {"));
        assert!(stream.ends_with(b"\n\n"));
        assert!(
            !stream
                .windows(b"event:".len())
                .any(|window| window == b"event:")
        );
    }
    let builder = renderer
        .sse_builder_with_id("request-fixed")
        .body(())
        .unwrap();
    assert_eq!(builder.headers()["x-accel-buffering"], "no");
    assert_eq!(builder.headers()["x-request-id"], "request-fixed");
    assert_eq!(
        errors::downstream_status(StatusCode::BAD_GATEWAY),
        (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL")
    );
}

#[path = "tests/classifier.rs"]
mod classifier;
