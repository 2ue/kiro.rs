use super::*;
use crate::platform::ShapingInputs;
use serde_json::json;

fn build(body: &Bytes, path: &str) -> Arc<GeminiRequestCache> {
    Arc::new(from_body_and_uri(body, &Method::POST, &path.parse().unwrap()).unwrap())
}

#[test]
fn url_facts_win_over_body_and_query_keys_are_removed_before_caching() {
    let body=Bytes::from_static(br#"{"model":"models/body-wrong","stream":false,"contents":[],"generationConfig":{"maxOutputTokens":32}}"#);
    let cache = build(
        &body,
        "/gemini/cc/v1/models/url-right:streamGenerateContent?key=synthetic-secret&%6bey=second&alt=sse&x=one&x=two",
    );
    assert_eq!(
        cache.endpoint.version,
        super::super::ingress::GeminiVersion::V1
    );
    assert!(cache.endpoint.downstream_sse);
    assert_eq!(
        cache.downstream_query,
        vec![
            ("alt".into(), "sse".into()),
            ("x".into(), "one".into()),
            ("x".into(), "two".into())
        ]
    );
    let facts = cache.facts();
    assert_eq!(facts.platform, Platform::Gemini);
    assert_eq!(facts.requested_model.as_deref(), Some("url-right"));
    assert!(facts.stream);
    assert_eq!(facts.max_output_tokens, Some(32));
    assert_eq!(facts.metadata_conversation_id, None);
    assert!(!facts.top_level_cache_marker);
    assert!(!facts.endpoint_label.contains("url-right"));
    let routing = GEMINI_REQUEST_CACHE_CODEC.routing(&facts);
    assert_eq!(routing.requested_model(), Some("url-right"));
    assert!(routing.is_stream());
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.effective_raw_model(&facts, &body),
        Some("url-right".into())
    );
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.raw_payload_parse_count(&facts),
        1
    );
}

#[test]
fn shared_parsed_dom_is_reused_across_getters_and_cloned_facts() {
    let body=Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}],"tools":[{"functionDeclarations":[{"name":"a"},{"name":"a"},{"name":"b"}]}]}"#);
    let cache = build(&body, "/gemini/v1beta/models/m:generateContent");
    let facts = cache.clone().facts();
    for _ in 0..4 {
        let projection = GEMINI_REQUEST_CACHE_CODEC
            .projection_cache(&facts, &body)
            .unwrap();
        let projected = source(projection.platform_cache.as_ref()).unwrap();
        assert!(Arc::ptr_eq(&cache.parsed, &projected.parsed));
        assert_eq!(
            GEMINI_REQUEST_CACHE_CODEC.known_tool_names(&facts, &body),
            vec!["a", "b"]
        );
        assert!(
            GEMINI_REQUEST_CACHE_CODEC
                .stable_conversation_id(&facts)
                .is_some()
        );
        assert!(
            GEMINI_REQUEST_CACHE_CODEC
                .provided_input_tokens(&facts)
                .unwrap()
                > 0
        );
        assert!(
            super::super::shaping_inputs::GEMINI_SHAPING_INPUTS
                .input_tokens_from_cache(projection.platform_cache.as_ref())
                > 0
        );
    }
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.raw_payload_parse_count(&facts),
        1
    );
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.raw_payload_parse_count(&facts.clone()),
        1
    );
}

#[test]
fn effective_rebind_refreshes_dom_once_without_changing_endpoint_or_sibling() {
    let original =
        Bytes::from_static(br#"{"contents":[],"generationConfig":{"maxOutputTokens":8}}"#);
    let first=Bytes::from_static(br#"{"model":"wrong","contents":[{"role":"user","parts":[{"text":"effective payload"}]}],"generationConfig":{"maxOutputTokens":16}}"#);
    let second =
        Bytes::from_static(br#"{"contents":[],"generationConfig":{"maxOutputTokens":64}}"#);
    let facts = build(&original, "/gemini/v1beta/models/url-model:generateContent").facts();
    let sibling = facts.clone();
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.requested_max_tokens(&facts, &original, &first),
        Some(16)
    );
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.requested_max_tokens(&facts, &original, &first),
        Some(16)
    );
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.raw_payload_parse_count(&facts),
        2
    );
    let rebound = GEMINI_REQUEST_CACHE_CODEC.rebind_effective(
        &facts,
        &original,
        &first,
        RequestCacheRebind::RawOnly,
    );
    assert_eq!(rebound.requested_model.as_deref(), Some("url-model"));
    assert_eq!(rebound.max_output_tokens, Some(16));
    assert_eq!(
        source(sibling.platform_cache.as_ref()).unwrap().payload()["generationConfig"]["maxOutputTokens"],
        8
    );
    let rebound = GEMINI_REQUEST_CACHE_CODEC.rebind_effective(
        &rebound,
        &first,
        &second,
        RequestCacheRebind::DeserializeEffective,
    );
    assert_eq!(rebound.max_output_tokens, Some(64));
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.raw_payload_parse_count(&rebound),
        3
    );
}

#[test]
fn optional_max_output_and_invalid_bodies_do_not_invent_defaults() {
    for (config, expected) in [
        (json!({}), None),
        (json!({"maxOutputTokens":0}), Some(0)),
        (json!({"maxOutputTokens":-1}), None),
        (json!({"maxOutputTokens":2147483648_u64}), None),
        (json!({"maxOutputTokens":null}), None),
    ] {
        let body = Bytes::from(json!({"contents":[],"generationConfig":config}).to_string());
        assert_eq!(
            build(&body, "/gemini/v1beta/models/m:generateContent")
                .facts()
                .max_output_tokens,
            expected
        );
    }
    for body in [
        Bytes::from_static(b"[]"),
        Bytes::from_static(b"null"),
        Bytes::from_static(b"invalid"),
    ] {
        assert!(
            from_body_and_uri(
                &body,
                &Method::POST,
                &"/gemini/v1beta/models/m:generateContent".parse().unwrap()
            )
            .is_err()
        );
    }
    let body = Bytes::from_static(br#"{"contents":[]}"#);
    let facts = build(&body, "/gemini/v1beta/models/m:countTokens").facts();
    assert_eq!(facts.action, RequestAction::CountTokens);
    assert!(!GEMINI_REQUEST_CACHE_CODEC.top_level_cache_marker(&facts));
    assert_eq!(GEMINI_REQUEST_CACHE_CODEC.top_level_cache_ttl(&facts), None);
    assert!(
        GEMINI_REQUEST_CACHE_CODEC
            .provided_breakdown(&facts, &body)
            .is_none()
    );
}

#[test]
fn invalid_effective_body_invalidates_old_dom_instead_of_reusing_original_fields() {
    let original =
        Bytes::from_static(br#"{"contents":[],"generationConfig":{"maxOutputTokens":8}}"#);
    let invalid = Bytes::from_static(b"[]");
    let facts = build(&original, "/gemini/v1beta/models/url-model:generateContent").facts();
    let rebound = GEMINI_REQUEST_CACHE_CODEC.rebind_effective(
        &facts,
        &original,
        &invalid,
        RequestCacheRebind::KeepProvided,
    );
    assert_eq!(rebound.max_output_tokens, None);
    assert_eq!(rebound.requested_model.as_deref(), Some("url-model"));
    assert!(
        GEMINI_REQUEST_CACHE_CODEC
            .projection_cache(&rebound, &invalid)
            .is_none()
    );
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.provided_input_tokens(&rebound),
        None
    );
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.stable_conversation_id(&rebound),
        None
    );
    assert_eq!(
        GEMINI_REQUEST_CACHE_CODEC.raw_payload_parse_count(&rebound),
        2
    );
}
