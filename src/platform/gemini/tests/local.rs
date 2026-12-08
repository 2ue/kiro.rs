use super::*;
use crate::config::ResolvedInjections;
use axum::body::{Body, to_bytes};

fn model(platform: Platform, id: &str, listed: bool) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform,
        listed,
        model: id.into(),
        display_name: format!("Display {id}"),
        description: Some("ignored description".into()),
        max_input_tokens: Some(8192),
        max_output_tokens: Some(1024),
        supports_prompt_caching: Some(true),
        supported_input_types: vec!["text".into()],
        source: Some("synthetic".into()),
    }
}

async fn value(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

fn request(body: &Value) -> Request {
    Request::builder()
        .method("POST")
        .uri("/gemini/cc/v1beta/models/url-model:countTokens?key=synthetic-secret")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn models_filter_platform_listed_and_exact_id_then_render_all_without_pagination() {
    let models = [
        model(Platform::Claude, "foo", true),
        model(Platform::Gemini, "models/Foo", true),
        model(Platform::Gemini, "bar", false),
        model(Platform::Gemini, "z", true),
    ];
    let listed = GEMINI_LOCAL_ENDPOINTS.listed_models(&models);
    assert_eq!(
        listed
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec!["foo", "z"]
    );
    assert!(
        GEMINI_LOCAL_ENDPOINTS
            .listed_model(&models, " models/FOO ")
            .is_some()
    );
    assert!(
        GEMINI_LOCAL_ENDPOINTS
            .listed_model(&models, "foo-thinking")
            .is_none()
    );
    assert!(
        GEMINI_LOCAL_ENDPOINTS
            .listed_model(&models, "bar")
            .is_none()
    );
    let body = value(GEMINI_LOCAL_ENDPOINTS.models_list(
        listed,
        &ModelListQuery {
            limit: Some(1),
            after_id: Some("z".into()),
            before_id: Some("foo".into()),
        },
    ))
    .await;
    assert_eq!(body["models"].as_array().unwrap().len(), 2);
    assert!(body.get("nextPageToken").is_none());
    assert_eq!(
        body["models"][0],
        json!({"name":"models/foo","baseModelId":"foo","version":"","displayName":"Display models/Foo","description":"","inputTokenLimit":8192,"outputTokenLimit":1024,"supportedGenerationMethods":["generateContent","streamGenerateContent","countTokens"]})
    );
}

#[tokio::test]
async fn missing_catalog_limits_do_not_use_claude_defaults() {
    let mut catalog = model(Platform::Gemini, "unknown-limits", true);
    catalog.max_input_tokens = None;
    catalog.max_output_tokens = None;
    let listed = GEMINI_LOCAL_ENDPOINTS.listed_models(&[catalog]);
    let body = value(GEMINI_LOCAL_ENDPOINTS.model_get(listed.into_iter().next().unwrap())).await;
    assert_eq!(body["inputTokenLimit"], Value::Null);
    assert_eq!(body["outputTokenLimit"], 0);
}

#[tokio::test]
async fn count_tokens_wrapped_unwrapped_and_zero_input_have_local_protocol_shape() {
    let raw = json!({"contents":[{"role":"user","parts":[{"text":"local estimate"}]}]});
    let mut results = Vec::new();
    for body in [
        raw.clone(),
        json!({"generateContentRequest":raw.clone()}),
        json!({}),
    ] {
        let input = GEMINI_LOCAL_ENDPOINTS
            .decode_count_tokens(request(&body))
            .await
            .unwrap();
        let observed = std::sync::Mutex::new(None);
        let record = |request_id: Option<&str>, endpoint: &str, model: &str, tokens: i32| {
            *observed.lock().unwrap() = Some((
                request_id.map(str::to_string),
                endpoint.to_string(),
                model.to_string(),
                tokens,
            ));
        };
        let injections = ResolvedInjections::default();
        let response = GEMINI_LOCAL_ENDPOINTS
            .count_tokens(
                CountTokensContext {
                    endpoint: "/gemini/cc/v1beta/models/{model}:countTokens",
                    capture_request_id: Some("synthetic-capture"),
                    injections: &injections,
                    apply_prompt_injections: true,
                    image_processing: None,
                    record_result: &record,
                },
                input,
            )
            .await
            .unwrap();
        assert_eq!(
            response.extensions().get::<CaptureRequestId>().unwrap().0,
            "synthetic-capture"
        );
        let result = value(response).await;
        assert!(result["totalTokens"].as_i64().unwrap() >= 1);
        assert!(result.get("input_tokens").is_none());
        assert_eq!(observed.lock().unwrap().as_ref().unwrap().2, "url-model");
        results.push(result["totalTokens"].as_i64().unwrap());
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[2], 1);
}

#[tokio::test]
async fn count_tokens_decode_errors_are_gemini_and_do_not_echo_query_secret() {
    for body in ["[]", "not json", r#"{"generateContentRequest":null}"#] {
        let request = Request::builder()
            .method("POST")
            .uri("/gemini/cc/v1beta/models/m:countTokens?key=synthetic-secret")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = GEMINI_LOCAL_ENDPOINTS
            .decode_count_tokens(request)
            .await
            .err()
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = value(response).await;
        assert_eq!(body["error"]["status"], "INVALID_ARGUMENT");
        assert!(!body.to_string().contains("synthetic-secret"));
    }
}

#[tokio::test]
async fn count_tokens_uses_original_uri_without_capture_or_protocol_field_rewrites() {
    let mut request = Request::builder()
        .method("POST")
        .uri("/nested/internal")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"model":"models/body-model","contents":[]}"#))
        .unwrap();
    request.extensions_mut().insert(OriginalUri(
        "/gemini/cc/v1/models/url-model:countTokens?key=synthetic-secret"
            .parse()
            .unwrap(),
    ));
    let input = GEMINI_LOCAL_ENDPOINTS
        .decode_count_tokens(request)
        .await
        .unwrap();
    assert_eq!(
        input
            .downcast_ref::<GeminiCountTokensRequest>()
            .unwrap()
            .model,
        "url-model"
    );
    assert_eq!(
        input
            .downcast_ref::<GeminiCountTokensRequest>()
            .unwrap()
            .body["model"],
        "models/body-model"
    );
    let injections = ResolvedInjections::default();
    let record =
        |_: Option<&str>, _: &str, _: &str, _: i32| panic!("inactive capture must not record");
    let response = GEMINI_LOCAL_ENDPOINTS
        .count_tokens(
            CountTokensContext {
                endpoint: "/gemini/cc/v1/models/{model}:countTokens",
                capture_request_id: None,
                injections: &injections,
                apply_prompt_injections: true,
                image_processing: None,
                record_result: &record,
            },
            input,
        )
        .await
        .unwrap();
    assert!(response.extensions().get::<CaptureRequestId>().is_none());
    assert_eq!(value(response).await, json!({"totalTokens":1}));
}
