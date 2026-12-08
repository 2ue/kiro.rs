use super::super::request_cache::GEMINI_REQUEST_CACHE_CODEC;
use super::*;
use crate::config::{PrefixToolCachePolicy, StableSegmentCachePolicy};
use crate::platform::request_cache::RequestCacheCodec;

fn request() -> Value {
    json!({"toolConfig":{"functionCallingConfig":{"mode":"AUTO"}},"tools":[{"functionDeclarations":[{"name":"f","parameters":{"type":"OBJECT"}}]}],"systemInstruction":{"parts":[{"text":"system"},{"text":"second system"}]},"contents":[{"role":"user","parts":[{"text":"old user"}]},{"role":"model","parts":[{"text":"old model"},{"functionCall":{"name":"f","args":{"n":1}}}]},{"role":"user","parts":[{"text":"current user"}]},{"role":"model","parts":[{"text":"after current"}]}]})
}

fn kinds(blocks: &[CacheBlock]) -> Vec<&str> {
    blocks
        .iter()
        .map(|block| block.value["kind"].as_str().unwrap())
        .collect()
}

#[test]
fn full_blocks_follow_prelude_tools_system_message_order_and_have_no_ttl() {
    let blocks = cache_blocks(&request(), CacheBlockStrategy::Full);
    assert_eq!(
        kinds(&blocks),
        vec![
            "request_prelude",
            "tool",
            "system",
            "system",
            "message",
            "message",
            "message",
            "message",
            "message"
        ]
    );
    assert_eq!(
        blocks.iter().filter(|block| block.is_message_end).count(),
        4
    );
    assert!(
        blocks
            .iter()
            .all(|block| block.ttl.is_none() && block.tokens > 0)
    );
    assert!(GEMINI_SHAPING_INPUTS.canonical_ignored_keys().is_empty());
}

#[test]
fn prefix_tool_excludes_last_message_and_uses_last_user_for_optional_stable_prefix() {
    let value = request();
    let blocks = cache_blocks(
        &value,
        CacheBlockStrategy::PrefixTool(PrefixToolCachePolicy::default()),
    );
    assert!(!kinds(&blocks).contains(&"request_prelude"));
    assert!(
        !blocks
            .iter()
            .any(|block| block.value.to_string().contains("after current"))
    );
    let policy = PrefixToolCachePolicy {
        cache_current_user_stable_prefix: true,
        current_user_stable_prefix_max_tokens: 128,
        ..Default::default()
    };
    let blocks = cache_blocks(&value, CacheBlockStrategy::PrefixTool(policy));
    assert_eq!(
        blocks.last().unwrap().value["kind"],
        "current_user_stable_prefix"
    );
    assert_eq!(blocks.last().unwrap().value["part"]["text"], "current user");
    assert_eq!(
        blocks
            .iter()
            .filter(|block| block.value.to_string().contains("current user"))
            .count(),
        1
    );
}

#[test]
fn stable_segment_selection_honors_content_switches_and_history_limit_without_ttl_controls() {
    let value = request();
    let policy = StableSegmentCachePolicy {
        include_tools: false,
        include_system: false,
        include_history: true,
        history_message_limit: 1,
        honor_explicit_cache_control: true,
        auto_cache_tools: true,
        auto_cache_system: true,
        auto_cache_history_message_ends: true,
        default_ttl_secs: 3600,
        ..Default::default()
    };
    let blocks = cache_blocks(&value, CacheBlockStrategy::StableSegment(policy));
    assert_eq!(
        kinds(&blocks),
        vec!["request_prelude", "message", "message"]
    );
    assert_eq!(blocks[1].value["role"], "model");
    assert_eq!(blocks[2].value["part"]["functionCall"]["name"], "f");
    assert!(blocks.iter().all(|block| block.ttl.is_none()));
    let policy = StableSegmentCachePolicy {
        include_tools: false,
        include_system: false,
        include_history: false,
        ..Default::default()
    };
    assert_eq!(
        cache_blocks(&value, CacheBlockStrategy::StableSegment(policy)).len(),
        1
    );
}

#[test]
fn unicode_current_user_prefix_respects_cap_and_never_splits_characters() {
    let value = json!({"contents":[{"role":"user","parts":[{"text":"中文稳定前缀".repeat(200)}]},{"role":"model","parts":[{"text":"tail"}]}]});
    let policy = StableSegmentCachePolicy {
        include_tools: false,
        include_system: false,
        include_history: false,
        cache_current_user_stable_prefix: true,
        current_user_stable_prefix_max_tokens: 80,
        ..Default::default()
    };
    let blocks = cache_blocks(&value, CacheBlockStrategy::StableSegment(policy));
    assert_eq!(blocks.len(), 2);
    assert!(blocks[1].tokens <= 80 && blocks[1].tokens > 0);
    let text = blocks[1].value["part"]["text"].as_str().unwrap();
    assert!("中文稳定前缀".repeat(200).starts_with(text));
    assert!(blocks[1].ttl.is_none());
}

#[test]
fn conversation_hash_is_key_order_stable_but_preserves_ids_and_uses_first_user() {
    let a:Value=serde_json::from_str(r#"{"tools":[{"z":2,"a":1}],"contents":[{"role":"user","parts":[{"text":"first","request_id":"real-business-field"}]},{"role":"model","parts":[{"text":"later"}]}]}"#).unwrap();
    let mut b:Value=serde_json::from_str(r#"{"contents":[{"parts":[{"request_id":"real-business-field","text":"first"}],"role":"user"},{"role":"model","parts":[{"text":"changed later"}]}],"tools":[{"a":1,"z":2}]}"#).unwrap();
    let id = conversation_id(&a);
    assert_eq!(id, "7c5b8662-5d8e-5ece-8292-c1610bf1a397");
    assert_eq!(id, conversation_id(&b));
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 5);
    b["contents"][0]["parts"][0]["request_id"] = json!("other-business-field");
    assert_ne!(id, conversation_id(&b));
    let no_user = json!({"contents":[{"role":"model","parts":[{"text":"one"}]}]});
    let changed = json!({"contents":[{"role":"model","parts":[{"text":"two"}]}]});
    assert_ne!(conversation_id(&no_user), conversation_id(&changed));
}

#[test]
fn token_estimation_counts_all_supported_inputs_and_wrapper() {
    let tool = json!({"functionDeclarations":[{"name":"f"}]});
    let value = json!({"systemInstruction":{"parts":[{"text":"system"}]},"tools":[tool.clone()],"contents":[{"parts":[{"text":"text"},{"functionCall":{"name":"f","args":{"a":1}}},{"functionResponse":{"name":"f","response":{"b":2}}},{"executableCode":{"code":"x=1"}},{"codeExecutionResult":{"output":"1"}},{"inlineData":{"data":"AA=="}},{"fileData":{"fileUri":"gs://synthetic"}}]}]});
    let expected = ["system", "text", "f", "f", "x=1", "1"]
        .into_iter()
        .map(text_tokens)
        .sum::<i32>()
        + json_tokens(&json!({"a":1}))
        + json_tokens(&json!({"b":2}))
        + json_tokens(&tool)
        + tokens::estimate_image_tokens_from_base64_or_data_url("AA==") as i32
        + tokens::DEFAULT_IMAGE_TOKENS as i32;
    assert_eq!(input_tokens(&value), expected);
    assert_eq!(
        input_tokens(&json!({"generateContentRequest":value})),
        expected
    );
}

#[test]
fn cache_eligibility_uses_only_minimum_prefix_length_and_never_ttl_marker() {
    let short =
        Bytes::from(json!({"contents":[{"role":"user","parts":[{"text":"short"}]}]}).to_string());
    let long=Bytes::from(json!({"contents":[{"role":"user","parts":[{"text":"字".repeat(6000)}]}],"cache_control":{"ttl":"1h"}}).to_string());
    assert_eq!(
        GEMINI_SHAPING_INPUTS.min_cacheable_tokens(" models/GEMINI-2.5-flash "),
        2048
    );
    assert_eq!(
        GEMINI_SHAPING_INPUTS.min_cacheable_tokens("gemini-3.8-flash"),
        4096
    );
    assert!(!GEMINI_SHAPING_INPUTS.qualifies_for_cache(&short, false, "gemini-2.5-flash"));
    assert!(GEMINI_SHAPING_INPUTS.qualifies_for_cache(&long, true, "gemini-3.8-flash"));
    assert_eq!(
        GEMINI_SHAPING_INPUTS.request_cache_ttl(&long),
        RequestCacheTtl(None)
    );
    assert_eq!(
        GEMINI_SHAPING_INPUTS.request_cache_ttl_from_cache(&(), Some(CacheWriteTtl::OneHour)),
        RequestCacheTtl(None)
    );
    let cache = super::super::request_cache::from_body_and_uri(
        &long,
        &axum::http::Method::POST,
        &"/gemini/v1beta/models/m:generateContent".parse().unwrap(),
    )
    .unwrap();
    let facts = std::sync::Arc::new(cache).facts();
    assert!(GEMINI_SHAPING_INPUTS.qualifies_for_cache_from_cache(
        facts.platform_cache.as_ref(),
        true,
        false,
        "gemini-3.8-flash"
    ));
    assert_eq!(
        GEMINI_SHAPING_INPUTS.input_tokens(&facts, &long),
        GEMINI_REQUEST_CACHE_CODEC
            .provided_input_tokens(&facts)
            .unwrap()
    );
    assert!(
        GEMINI_SHAPING_INPUTS
            .cache_blocks_from_cache(&(), CacheBlockStrategy::Full)
            .is_none()
    );
}
