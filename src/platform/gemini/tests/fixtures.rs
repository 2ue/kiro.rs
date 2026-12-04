use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::errors::ErrorClassifierConfig;
use crate::common::contracts::stream::ParsedStreamEvent;
use crate::common::contracts::upstream_usage::CommitKind;
use crate::common::contracts::usage::CacheUsage;
use crate::platform::{Platform, adapter};

pub(crate) const INDEX: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gemini/index.json"
));
const READ: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gemini/usage/read-vectors.json"
));
const WRITE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/gemini/usage/roundtrip-vectors.json"
));

pub(crate) fn provenance(value: &Value) {
    assert_eq!(value["provenance"]["source"], "synthetic");
    assert_eq!(value["provenance"]["real_upstream_recording"], false);
    assert_eq!(
        value["provenance"]["contains_real_credentials_or_personal_data"],
        false
    );
}

pub(crate) fn index() -> Value {
    let value: Value = serde_json::from_str(INDEX).unwrap();
    provenance(&value);
    value
}

pub(crate) fn path(case: &Value, file: &str) -> PathBuf {
    let relative = case["path"]
        .as_str()
        .unwrap()
        .strip_prefix("fixtures/")
        .unwrap();
    let relative = Path::new(relative);
    assert!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    );
    assert!(relative.starts_with("gemini"));
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(relative)
        .join(file)
}

pub(crate) fn bytes(case: &Value, file: &str) -> Vec<u8> {
    std::fs::read(path(case, file)).unwrap_or_else(|error| panic!("{} {file}: {error}", case["id"]))
}

pub(crate) fn value(case: &Value, file: &str) -> Value {
    serde_json::from_slice(&bytes(case, file))
        .unwrap_or_else(|error| panic!("{} {file}: {error}", case["id"]))
}

pub(crate) fn headers(value: &Value) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in value["headers"].as_object().unwrap() {
        headers.insert(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value.as_str().unwrap()).unwrap(),
        );
    }
    headers
}

fn usage(value: &Value) -> CacheUsage {
    let n = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0) as i32;
    let input = n("input_tokens");
    let read = n("cache_read_input_tokens");
    let creation = n("cache_creation_input_tokens");
    CacheUsage {
        input_tokens: input,
        cache_read_input_tokens: read,
        cache_creation_input_tokens: creation,
        cache_creation_5m_input_tokens: n("cache_creation_5m_input_tokens"),
        cache_creation_1h_input_tokens: n("cache_creation_1h_input_tokens"),
        total_input_tokens: input.saturating_add(read).saturating_add(creation),
        output_tokens: n("output_tokens"),
    }
}

pub(crate) fn assert_usage(actual: Option<CacheUsage>, expected: &Value, label: &str) {
    if expected.is_null() {
        assert!(actual.is_none(), "{label}");
        return;
    }
    assert_eq!(actual, Some(usage(expected)), "{label}");
}

fn semantics(event: &Value, expected: &Value, label: &str) {
    let adapter = adapter(Platform::Gemini);
    let actual = adapter.stream_semantics().inspect(ParsedStreamEvent {
        explicit_event_name: None,
        explicit_error_event: false,
        value: event.is_object().then_some(event),
        done: event.as_str() == Some("[DONE]"),
    });
    assert_eq!(
        actual.has_first_output,
        expected["first_output"].as_bool().unwrap(),
        "{label}"
    );
    assert_eq!(
        actual.is_terminal,
        expected["terminal"].as_bool().unwrap(),
        "{label}"
    );
    assert_eq!(
        actual.is_error,
        expected["error"].as_bool().unwrap(),
        "{label}"
    );
    assert_eq!(
        actual.commits_pre_output,
        expected["commits_pre_output"].as_bool().unwrap(),
        "{label}"
    );
    assert_eq!(
        event
            .is_object()
            .then(|| adapter.stream_semantics().stop_reason(event))
            .flatten(),
        expected["stop_reason"].as_str().map(str::to_string),
        "{label}"
    );
}

#[test]
fn fixture_index_preserves_all_52_cases_and_synthetic_source_boundaries() {
    let index = index();
    let cases = index["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 52);
    for (kind, count) in [("stream", 16), ("non_stream", 13), ("error", 23)] {
        assert_eq!(
            cases.iter().filter(|case| case["kind"] == kind).count(),
            count
        );
    }
    let mut ids = std::collections::BTreeSet::new();
    for case in cases {
        assert!(ids.insert(format!("{}:{}", case["kind"], case["id"])));
        let expected = value(case, "expectation.json");
        provenance(&expected);
        assert_eq!(case["id"], expected["id"]);
        assert!(path(case, "headers.json").is_file());
    }
    assert_eq!(
        index["real_recording_gate"],
        "pending_at_least_two_user_provided_accounts"
    );
    assert_eq!(index["sdk_and_cli_gate"], "not_run");
}

#[test]
fn all_16_stream_cases_match_fixed_semantics_usage_and_model_rewrite() {
    let index = index();
    let adapter = adapter(Platform::Gemini);
    let mut count = 0;
    for case in index["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "stream")
    {
        count += 1;
        let events = value(case, "events.json");
        let expected = value(case, "expectation.json");
        let events = events.as_array().unwrap();
        let expected_events = expected["expected"].as_array().unwrap();
        assert_eq!(events.len(), expected_events.len(), "{}", case["id"]);
        let mut upstream_model = None;
        for (event, target) in events.iter().zip(expected_events) {
            let label = format!("{}:{}", case["id"], target["index"]);
            semantics(event, target, &label);
            assert_usage(
                event
                    .get("usageMetadata")
                    .and_then(|usage| adapter.usage_codec().read_usage_value(usage)),
                &target["generic_usage"],
                &label,
            );
            let slots = adapter.usage_codec().read_slots(event);
            assert_eq!(
                slots.values.len(),
                usize::from(event.get("usageMetadata").is_some_and(Value::is_object)),
                "{label}"
            );
            if let Some(slot) = slots.values.first() {
                assert_eq!(
                    slot.commit,
                    if target["terminal"].as_bool().unwrap() {
                        CommitKind::Commit
                    } else {
                        CommitKind::Observe
                    },
                    "{label}"
                );
            }
            if event.get("error").is_some_and(Value::is_object) {
                let mut rewritten = event.clone();
                assert_eq!(
                    adapter
                        .response_model_rewriter()
                        .rewrite_value(&mut rewritten, Some("fixture-client-model")),
                    None,
                    "{label}"
                );
                assert_eq!(rewritten, *event, "{label}");
            } else if event.is_object() {
                let client_model = expected
                    .get("return_request_model")
                    .and_then(Value::as_str)
                    .unwrap_or("fixture-client-model");
                let mut rewritten = event.clone();
                let (declared, _) = adapter
                    .response_model_rewriter()
                    .rewrite_value(&mut rewritten, Some(client_model))
                    .unwrap();
                if upstream_model.is_none() {
                    upstream_model = declared;
                }
                assert_eq!(rewritten["modelVersion"], client_model, "{label}");
                if let Some(model) = expected.get("expected_each_object_model_version") {
                    assert_eq!(rewritten["modelVersion"], *model, "{label}");
                }
                rewritten.as_object_mut().unwrap().remove("modelVersion");
                let mut original = event.clone();
                original.as_object_mut().unwrap().remove("modelVersion");
                assert_eq!(rewritten, original, "{label}");
            }
        }
        if let Some(expected_model) = expected.get("expected_upstream_response_model") {
            assert_eq!(
                upstream_model.as_deref(),
                expected_model.as_str(),
                "{}",
                case["id"]
            );
        }
    }
    assert_eq!(count, 16);
}

#[test]
fn all_13_nonstream_cases_match_strict_success_fixed_semantics_and_usage() {
    let index = index();
    let adapter = adapter(Platform::Gemini);
    let mut count = 0;
    for case in index["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "non_stream")
    {
        count += 1;
        let raw = bytes(case, "body.json");
        let body: Value = serde_json::from_slice(&raw).unwrap();
        let expected = value(case, "expectation.json");
        let label = case["id"].as_str().unwrap();
        let headers = headers(&value(case, "headers.json"));
        assert_eq!(
            adapter
                .upstream_request()
                .non_stream_success_is_valid(&headers, &raw),
            expected["valid_non_stream_success"].as_bool().unwrap(),
            "{label}"
        );
        semantics(&body, &expected["semantics"], label);
        assert_usage(
            body.get("usageMetadata")
                .and_then(|usage| adapter.usage_codec().read_usage_value(usage)),
            &expected["generic_usage"],
            label,
        );
        assert_eq!(
            adapter.error_classifier().success_body_is_error(&raw),
            expected["semantics"]["error"].as_bool().unwrap(),
            "{label}"
        );
    }
    assert_eq!(count, 13);
}

#[test]
fn all_23_error_cases_match_classifier_rows_and_exact_side_effects() {
    let index = index();
    let adapter = adapter(Platform::Gemini);
    let classifier = adapter.error_classifier();
    let mut count = 0;
    for case in index["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "error")
    {
        count += 1;
        let expected = value(case, "expectation.json");
        let header = value(case, "headers.json");
        let config = &expected["classifier_config"];
        let number =
            |key: &str, default| config.get(key).and_then(Value::as_u64).unwrap_or(default);
        let settings = ErrorClassifierConfig {
            rate_limit_cooldown_secs: number("rateLimitCooldownSecs", 17),
            server_error_cooldown_secs: 19,
            protocol_error_cooldown_secs: 23,
            model_unavailable_cooldown_secs: 29,
            model_unavailable_cooldown_enabled: true,
        };
        let status = StatusCode::from_u16(header["status"].as_u64().unwrap() as u16).unwrap();
        let failure = classifier.classify(
            status,
            Bytes::from(bytes(case, "body.json")),
            headers(&header),
            &settings,
            None,
        );
        let label = case["id"].as_str().unwrap();
        assert_eq!(
            classifier.route_error_type(&failure),
            expected["expected_class"].as_str().unwrap(),
            "{label}"
        );
        let raw_retry = if label == "bare_404_retry" {
            false
        } else {
            expected["retryable"].as_bool().unwrap()
        };
        assert_eq!(
            failure.retryable, raw_retry,
            "{label}: classifier raw retry; core retry policy separately replayed"
        );
        assert!(failure.raw_upstream_error.is_some(), "{label}");
        match expected["side_effect"].as_str().unwrap() {
            "none" => {
                assert!(failure.auto_disable_reason.is_none(), "{label}");
                assert!(failure.cooldown.is_none(), "{label}");
            }
            side if side.starts_with("auto_disable_") => {
                assert_eq!(
                    failure.auto_disable_reason.as_deref(),
                    Some(&side[13..]),
                    "{label}"
                );
                assert!(failure.cooldown.is_none(), "{label}");
            }
            "model_unavailable_cooldown" => {
                assert!(failure.auto_disable_reason.is_none());
                assert_eq!(
                    failure.cooldown.as_ref().map(|(_, reason)| reason.as_str()),
                    Some("model_unavailable")
                );
                assert_eq!(
                    failure.cooldown.as_ref().unwrap().0,
                    Duration::from_secs(29)
                );
            }
            "cooldown_and_transient_failure" | "transient_failure" => {
                assert!(failure.auto_disable_reason.is_none());
                assert_eq!(
                    failure.cooldown.as_ref().map(|(_, reason)| reason.as_str()),
                    expected["expected_class"].as_str(),
                    "{label}"
                );
            }
            other => panic!("unhandled fixed side effect: {other}"),
        }
        if let Some(seconds) = expected["retry_delay_seconds"].as_f64() {
            assert_eq!(
                failure.cooldown.as_ref().unwrap().0,
                Duration::from_secs_f64(seconds),
                "{label}"
            );
        }
    }
    assert_eq!(count, 23);
}

#[test]
fn nine_write_and_three_read_vectors_have_exact_fixed_fields_and_zero_creation() {
    let codec = adapter(Platform::Gemini).usage_codec();
    let reads: Value = serde_json::from_str(READ).unwrap();
    let writes: Value = serde_json::from_str(WRITE).unwrap();
    provenance(&reads);
    provenance(&writes);
    assert_eq!(reads["vectors"].as_array().unwrap().len(), 3);
    assert_eq!(writes["vectors"].as_array().unwrap().len(), 9);
    for vector in reads["vectors"].as_array().unwrap() {
        assert_usage(
            codec.read_usage_value(&vector["value"]),
            &vector["expected"],
            vector["id"].as_str().unwrap(),
        );
    }
    for vector in writes["vectors"].as_array().unwrap() {
        let label = vector["id"].as_str().unwrap();
        let target = usage(&vector["reported"]);
        let mut written = vector["original"].clone();
        codec.write_usage_value(&mut written, target).unwrap();
        if let Some(fields) = vector.get("expected").and_then(Value::as_object) {
            for (key, value) in fields {
                assert_eq!(written.get(key), Some(value), "{label}:{key}");
            }
        }
        if let Some(absent) = vector.get("absent").and_then(Value::as_array) {
            for key in absent {
                assert!(
                    written.get(key.as_str().unwrap()).is_none(),
                    "{label}:{key}"
                );
            }
        }
        if let Some(details) = vector.get("expected_prompt_details") {
            assert_eq!(
                Value::Array(
                    written["promptTokensDetails"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|item| item["tokenCount"].clone())
                        .collect()
                ),
                *details,
                "{label}"
            );
        }
        for (key, value) in vector["original"].as_object().unwrap() {
            if ![
                "promptTokenCount",
                "cachedContentTokenCount",
                "toolUsePromptTokenCount",
                "thoughtsTokenCount",
                "candidatesTokenCount",
                "totalTokenCount",
                "promptTokensDetails",
                "cacheTokensDetails",
                "candidatesTokensDetails",
                "toolUsePromptTokensDetails",
            ]
            .contains(&key.as_str())
            {
                assert_eq!(written.get(key), Some(value), "{label}:{key}");
            }
        }
        let back = codec.read_reported_usage(&written).unwrap();
        assert_eq!(
            back.input_tokens,
            target.input_tokens + target.cache_creation_input_tokens,
            "{label}"
        );
        assert_eq!(
            back.cache_read_input_tokens, target.cache_read_input_tokens,
            "{label}"
        );
        assert_eq!(back.output_tokens, target.output_tokens, "{label}");
        assert_eq!(back.cache_creation_input_tokens, 0, "{label}");
    }
}

#[test]
fn array_encoder_replays_all_16_fixed_byte_schedules_to_object_sequence() {
    let index = index();
    let mut count = 0;
    for case in index["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "stream")
    {
        count += 1;
        let raw = bytes(case, "response.sse");
        let schedule = value(case, "chunk-schedule.json");
        let events = value(case, "events.json");
        assert_eq!(schedule["source"], "synthetic");
        assert_eq!(schedule["total_bytes"].as_u64().unwrap(), raw.len() as u64);
        let mut encoder = crate::platform::gemini::array_encoder::GeminiArrayEncoder::default();
        let mut output = Vec::new();
        let mut offset = 0;
        for chunk in schedule["chunks"].as_array().unwrap() {
            assert_eq!(chunk["offset"].as_u64().unwrap(), offset as u64);
            let end = offset + chunk["length"].as_u64().unwrap() as usize;
            output.extend(encoder.push(&raw[offset..end]).unwrap());
            offset = end;
        }
        assert_eq!(offset, raw.len());
        output.extend(encoder.finish().unwrap());
        let expected: Vec<Value> = events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event.is_object())
            .cloned()
            .collect();
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            Value::Array(expected),
            "{}",
            case["id"]
        );
    }
    assert_eq!(count, 16);
}
