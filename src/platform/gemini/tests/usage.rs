use super::*;
use serde_json::json;

const VECTORS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gemini/usage/roundtrip-vectors.json"
));
const READ_VECTORS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gemini/usage/read-vectors.json"
));

fn fixture(source: &str) -> Value {
    let value: Value = serde_json::from_str(source).unwrap();
    assert_eq!(value["provenance"]["source"], "synthetic");
    assert_eq!(value["provenance"]["real_upstream_recording"], false);
    value
}

fn target(value: &Value) -> CacheUsage {
    let mut usage = generic(
        count(value, "input_tokens"),
        count(value, "cache_read_input_tokens"),
        count(value, "output_tokens"),
    );
    usage.cache_creation_input_tokens = count(value, "cache_creation_input_tokens");
    usage
}

#[test]
fn synthetic_read_vectors_follow_platform_formula_without_cache_creation() {
    for vector in fixture(READ_VECTORS)["vectors"].as_array().unwrap() {
        let actual = GEMINI_USAGE_CODEC
            .read_usage_value(&vector["value"])
            .unwrap();
        assert_eq!(actual, target(&vector["expected"]), "{}", vector["id"]);
    }
    for value in [json!(null), json!([]), json!(3)] {
        assert!(GEMINI_USAGE_CODEC.read_usage_value(&value).is_none());
    }
    assert_eq!(
        GEMINI_USAGE_CODEC.read_usage_value(&json!({})),
        Some(generic(0, 0, 0))
    );
}

#[test]
fn synthetic_write_vectors_roundtrip_preserve_optional_fields_and_details() {
    for vector in fixture(VECTORS)["vectors"].as_array().unwrap() {
        let mut value = vector["original"].clone();
        let reported = target(&vector["reported"]);
        GEMINI_USAGE_CODEC
            .write_usage_value(&mut value, reported)
            .unwrap();
        for (key, expected) in vector
            .get("expected")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            assert_eq!(value.get(key), Some(expected), "{} {key}", vector["id"]);
        }
        for absent in vector
            .get("absent")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            assert!(
                value.get(absent.as_str().unwrap()).is_none(),
                "{}",
                vector["id"]
            );
        }
        if let Some(expected) = vector.get("expected_prompt_details") {
            let actual = value["promptTokensDetails"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["tokenCount"].clone())
                .collect::<Vec<_>>();
            assert_eq!(Value::Array(actual), *expected, "{}", vector["id"]);
        }
        let back = GEMINI_USAGE_CODEC.read_reported_usage(&value).unwrap();
        assert_eq!(
            back,
            generic(
                reported
                    .input_tokens
                    .saturating_add(reported.cache_creation_input_tokens),
                reported.cache_read_input_tokens,
                reported.output_tokens
            ),
            "{}",
            vector["id"]
        );
        assert_eq!(
            value[TOTAL].as_u64().unwrap(),
            [PROMPT, TOOL, OUTPUT, THOUGHT]
                .into_iter()
                .map(|key| u64::from(count(&value, key) as u32))
                .sum::<u64>()
        );
        for key in ["serviceTier", "syntheticOpaqueMetadata"] {
            assert_eq!(value.get(key), vector["original"].get(key));
        }
        for (field, counter) in DETAILS {
            let Some(items) = value.get(field).and_then(Value::as_array) else {
                continue;
            };
            if wide_count(&vector["original"], counter) == 0 || items.is_empty() {
                assert_eq!(value[field], vector["original"][field]);
            } else {
                let sum: i64 = items
                    .iter()
                    .map(|item| wide_count(item, "tokenCount"))
                    .sum();
                assert_eq!(sum, wide_count(&value, counter), "{} {field}", vector["id"]);
            }
        }
    }
}

#[test]
fn details_null_empty_invalid_and_zero_denominator_preserve_original_shape() {
    let original = json!({
        "promptTokenCount": 4, "candidatesTokenCount": 0,
        "promptTokensDetails": null, "cacheTokensDetails": [],
        "candidatesTokensDetails": [{"modality":"TEXT", "tokenCount":0}],
        "toolUsePromptTokensDetails": "opaque", "serviceTier":"flex"
    });
    let mut value = original.clone();
    GEMINI_USAGE_CODEC
        .write_usage_value(&mut value, generic(10, 3, 5))
        .unwrap();
    for key in [
        "promptTokensDetails",
        "cacheTokensDetails",
        "candidatesTokensDetails",
        "toolUsePromptTokensDetails",
        "serviceTier",
    ] {
        assert_eq!(value[key], original[key], "{key}");
    }
    let mut value = json!({"promptTokenCount": 2, "promptTokensDetails": [null, {"modality":"TEXT", "tokenCount":2}, null], "candidatesTokenCount":0});
    GEMINI_USAGE_CODEC
        .write_usage_value(&mut value, generic(7, 0, 0))
        .unwrap();
    assert_eq!(
        value["promptTokensDetails"],
        json!([null, {"modality":"TEXT", "tokenCount":7}, null])
    );
}

#[test]
fn malformed_and_large_counts_clamp_without_overflow_or_negative_usage() {
    let value = json!({"promptTokenCount":u64::MAX,"cachedContentTokenCount":i32::MAX,"toolUsePromptTokenCount":u64::MAX,"candidatesTokenCount":u64::MAX,"thoughtsTokenCount":u64::MAX});
    assert_eq!(
        GEMINI_USAGE_CODEC.read_usage_value(&value),
        Some(generic(i32::MAX, i32::MAX, i32::MAX))
    );
    let mut value = json!({"promptTokenCount":-8,"cachedContentTokenCount":null,"candidatesTokenCount":"6","thoughtsTokenCount":1.5});
    assert_eq!(
        GEMINI_USAGE_CODEC.read_usage_value(&value),
        Some(generic(0, 0, 0))
    );
    GEMINI_USAGE_CODEC
        .write_usage_value(&mut value, generic(i32::MAX, i32::MAX, i32::MAX))
        .unwrap();
    assert_eq!(value[PROMPT], i64::from(i32::MAX) * 2);
    assert_eq!(value[CACHED], i32::MAX);
    assert_eq!(value[TOTAL], i64::from(i32::MAX) * 3);
    let back = GEMINI_USAGE_CODEC.read_usage_value(&value).unwrap();
    assert_eq!(back.input_tokens, i32::MAX);
    assert_eq!(back.cache_creation_input_tokens, 0);
    let mut not_object = json!([]);
    assert_eq!(
        GEMINI_USAGE_CODEC.write_usage_value(&mut not_object, generic(1, 0, 1)),
        None
    );
    let mut value = json!({"thoughtsTokenCount":i32::MAX,"candidatesTokenCount":i32::MAX});
    GEMINI_USAGE_CODEC
        .write_usage_value(&mut value, generic(0, 0, i32::MAX))
        .unwrap();
    assert_eq!(value[THOUGHT], 1_073_741_824_i32);
    assert_eq!(value[OUTPUT], 1_073_741_823_i32);
    let mut value = json!({"thoughtsTokenCount":u64::MAX,"candidatesTokenCount":u64::MAX});
    GEMINI_USAGE_CODEC
        .write_usage_value(&mut value, generic(i32::MAX, i32::MAX, i32::MAX))
        .unwrap();
    assert_eq!(value[THOUGHT], 1_073_741_824_i32);
    assert_eq!(value[OUTPUT], 1_073_741_823_i32);
    assert_eq!(
        GEMINI_USAGE_CODEC.read_usage_value(&value),
        Some(generic(i32::MAX, i32::MAX, i32::MAX))
    );
}

#[test]
fn top_level_slot_commit_is_only_current_event_and_raw_patch_total_means_creation() {
    let preview = json!({"usageMetadata":{"promptTokenCount":20,"cachedContentTokenCount":5,"toolUsePromptTokenCount":2,"candidatesTokenCount":3,"thoughtsTokenCount":4,"totalTokenCount":999}});
    let slots = GEMINI_USAGE_CODEC.read_slots(&preview);
    assert_eq!(slots.values.len(), 1);
    assert_eq!(slots.values[0].slot, UsageSlot::TopLevel);
    assert_eq!(slots.values[0].commit, CommitKind::Observe);
    let mut terminal = preview.clone();
    terminal["candidates"] = json!([{"finishReason":"STOP"}]);
    assert_eq!(
        GEMINI_USAGE_CODEC.read_slots(&terminal).values[0].commit,
        CommitKind::Commit
    );
    let later = json!({"usageMetadata":{"promptTokenCount":1}});
    assert_eq!(
        GEMINI_USAGE_CODEC.read_slots(&later).values[0].commit,
        CommitKind::Observe
    );
    assert!(
        GEMINI_USAGE_CODEC
            .read_slots(&json!({"usageMetadata":null}))
            .values
            .is_empty()
    );
    assert_eq!(
        GEMINI_USAGE_CODEC.read_raw_response_patch(&preview),
        UsagePatch {
            input: Some(17),
            output: Some(7),
            read: Some(5),
            total: Some(0),
            short: Some(0),
            long: Some(0)
        }
    );
    assert_eq!(
        GEMINI_USAGE_CODEC.read_raw_patch(&json!({})),
        UsagePatch::default()
    );
    assert_eq!(
        GEMINI_USAGE_CODEC.read_raw_response_patch(&json!({"usage":{"promptTokenCount":4}})),
        UsagePatch::default()
    );
}

#[test]
fn zero_repair_updates_combined_output_and_preserves_usage_shape() {
    let mut value = json!({"promptTokenCount":0,"candidatesTokenCount":0,"thoughtsTokenCount":0,"serviceTier":"standard"});
    GEMINI_USAGE_CODEC.repair_usage_fields(&mut value, Some(13), Some(9));
    assert_eq!(
        GEMINI_USAGE_CODEC.read_usage_value(&value),
        Some(generic(13, 0, 9))
    );
    assert_eq!(value["serviceTier"], "standard");
    let before = value.clone();
    GEMINI_USAGE_CODEC.repair_usage_fields(&mut value, None, None);
    assert_eq!(value, before);
}

#[test]
fn body_and_slot_methods_target_only_usage_metadata_and_preserve_other_fields() {
    let mut body = json!({"candidates":[],"opaque":[1,2]});
    assert_eq!(GEMINI_USAGE_CODEC.select_non_stream_candidate(&body), None);
    assert!(GEMINI_USAGE_CODEC.write_body_usage(&mut body, generic(8, 2, 4), true));
    assert_eq!(
        GEMINI_USAGE_CODEC.select_non_stream_candidate(&body),
        Some(("$.usageMetadata", "/usageMetadata"))
    );
    assert_eq!(
        GEMINI_USAGE_CODEC.body_usage_mut(&mut body).unwrap()[PROMPT],
        10
    );
    assert!(
        GEMINI_USAGE_CODEC
            .slot_value_mut(&mut body, UsageSlot::Message)
            .is_none()
    );
    assert!(
        GEMINI_USAGE_CODEC
            .slot_value_mut(&mut body, UsageSlot::Delta)
            .is_none()
    );
    assert!(GEMINI_USAGE_CODEC.repair_slot_mut(&mut body).is_some());
    assert!(!GEMINI_USAGE_CODEC.write_candidate_body_usage(
        &mut body,
        "/usage",
        generic(1, 0, 1),
        false
    ));
    assert!(!GEMINI_USAGE_CODEC.write_candidate_body_usage(
        &mut body,
        "/usageMetadata",
        generic(8, 2, 4),
        false
    ));
    assert_eq!(body["opaque"], json!([1, 2]));
    let before = body[SLOT].clone();
    let normalized = GEMINI_USAGE_CODEC.normalize(body.get_mut(SLOT).unwrap());
    assert!(!normalized.changed);
    assert_eq!(normalized.usage, Some(generic(8, 2, 4)));
    assert_eq!(body[SLOT], before);
    assert!(GEMINI_USAGE_CODEC.event_may_have_usage(br#"{"usageMetadata":{}}"#));
    assert!(GEMINI_USAGE_CODEC.event_may_have_usage(br#"{"usage\u004detadata":{}}"#));
    assert!(!GEMINI_USAGE_CODEC.event_may_have_usage(br#"{"candidates":[]}"#));
    assert!(GEMINI_USAGE_CODEC.is_non_stream_response(&body));
    assert!(!GEMINI_USAGE_CODEC.is_non_stream_response(&json!({"error":{},"usageMetadata":{}})));
}

#[test]
fn merge_uses_independent_maxima_and_always_clears_cache_creation() {
    let mut previous = generic(10, 8, 3);
    previous.cache_creation_input_tokens = 100;
    previous.cache_creation_5m_input_tokens = 90;
    let mut incoming = generic(5, 12, 9);
    incoming.cache_creation_1h_input_tokens = 55;
    assert_eq!(
        GEMINI_USAGE_CODEC.merge(Some(previous), incoming),
        generic(10, 12, 9)
    );
    assert_eq!(GEMINI_USAGE_CODEC.merge(None, incoming), generic(5, 12, 9));
}

#[test]
fn projection_and_response_estimation_include_thinking_and_tools() {
    let usage = json!({"promptTokenCount":20,"cachedContentTokenCount":5,"candidatesTokenCount":3,"thoughtsTokenCount":4});
    assert_eq!(
        GEMINI_USAGE_CODEC.projection_input(&usage),
        (Some(generic(15, 5, 7)), 7, true)
    );
    let value = json!({"candidates":[{"content":{"parts":[{"text":"合成思考","thought":true},{"functionCall":{}}]}}]});
    let expected = crate::common::tokens::count_tokens("合成思考") as i32 + 1;
    assert_eq!(
        GEMINI_USAGE_CODEC.estimate_non_stream_output(&value),
        Some(expected)
    );
    assert_eq!(
        GEMINI_USAGE_CODEC.estimate_fallback_output(&value),
        Some(expected)
    );
    assert_eq!(
        GEMINI_USAGE_CODEC
            .estimate_non_stream_output(&json!({"promptFeedback":{"blockReason":"SAFETY"}})),
        Some(0)
    );
    assert_eq!(
        GEMINI_USAGE_CODEC.estimate_fallback_output(&json!({"unknown":"text"})),
        None
    );
}

#[test]
fn production_types_roundtrip_for_deterministic_bounded_values() {
    let mut seed = 0x5eed_u64;
    for index in 0..4096 {
        let mut next = |bound: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 24) % bound) as i32
        };
        let p = next(400_001);
        let c = next(400_001);
        let t = next(10_001);
        let o = next(80_001);
        let h = next(80_001);
        let mut value =
            json!({"promptTokenCount":p,"candidatesTokenCount":o,"opaque":{"index":index}});
        if index & 1 != 0 {
            value[CACHED] = c.into();
        }
        if index & 2 != 0 {
            value[TOOL] = t.into();
        }
        if index & 4 != 0 {
            value[THOUGHT] = h.into();
        }
        let reported = generic(next(500_001), next(500_001), next(100_001));
        GEMINI_USAGE_CODEC
            .write_usage_value(&mut value, reported)
            .unwrap();
        assert_eq!(
            GEMINI_USAGE_CODEC.read_reported_usage(&value),
            Some(reported),
            "index={index} value={value}"
        );
    }
}
