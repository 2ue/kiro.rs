use super::*;
use crate::platform::gemini::fixtures as fixture;
use crate::platform::{Platform, adapter};
use serde_json::Value;

#[test]
fn all_16_fixed_fixture_streams_replay_real_attempt_usage_commit_lifecycle() {
    let index = fixture::index();
    let adapter = adapter(Platform::Gemini);
    let mut total = 0;
    for case in index["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "stream")
    {
        total += 1;
        let expected = fixture::value(case, "expectation.json");
        let events = fixture::value(case, "events.json");
        let targets = expected["expected"].as_array().unwrap();
        let events = events.as_array().unwrap();
        assert_eq!(events.len(), targets.len());
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
            platform: Platform::Gemini,
            ..Default::default()
        }));
        let mut plan =
            ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
        plan.platform = Platform::Gemini;
        let mut commits = 0;
        let mut model = None;
        for (event, target) in events.iter().zip(targets) {
            let label = format!("{}:{}", case["id"], target["index"]);
            let wire = if event.is_object() {
                format!("data: {event}\n\n")
            } else if event.as_str() == Some("[DONE]") {
                "data: [DONE]\n\n".into()
            } else {
                ": comment\n\n".into()
            };
            let before = capture.lock().stream_usage.committed;
            let mut batch = process_parsed_sse_event_with_plan_and_transcript(
                crate::dispatch::sse::parse(Bytes::from(wire)),
                None,
                Some(&capture),
                None,
                plan,
                None,
                expected["return_request_model"].as_str(),
            );
            if let Some(declared) = capture.lock().upstream_response_model.clone()
                && model.is_none()
            {
                model = Some(declared);
            }
            let after = capture.lock().stream_usage.committed;
            match target["usage_action"].as_str() {
                Some("preview") => {
                    assert!(before.is_none() && after.is_none(), "{label}");
                    assert!(capture.lock().reported.is_none(), "{label}");
                }
                Some("commit") => {
                    assert!(before.is_none() && after.is_some(), "{label}");
                    commits += 1;
                    fixture::assert_usage(
                        after.map(|usage| usage.reported),
                        &target["generic_usage"],
                        &label,
                    );
                }
                Some("after_commit_reuse") => {
                    let before = before.unwrap();
                    assert_eq!(after.unwrap().reported, before.reported, "{label}");
                    crate::dispatch::sse::ensure_joined(&mut batch.events[0]);
                    let actual = adapter.usage_codec().read_reported_usage(
                        &batch.events[0].joined_value().unwrap()["usageMetadata"],
                    );
                    assert_eq!(actual, Some(before.reported), "{label}");
                    assert_eq!(capture.lock().reported, Some(before.reported), "{label}");
                }
                None => {
                    assert_eq!(
                        before.map(|usage| usage.reported),
                        after.map(|usage| usage.reported),
                        "{label}"
                    );
                }
                Some(other) => panic!("unexpected fixture usage_action: {other}"),
            }
            if let Some(wanted) = expected.get("expected_each_object_model_version")
                && event.is_object()
            {
                crate::dispatch::sse::ensure_joined(&mut batch.events[0]);
                assert_eq!(
                    batch.events[0].joined_value().unwrap()["modelVersion"],
                    *wanted,
                    "{label}"
                );
            }
        }
        assert_eq!(
            commits,
            expected["expected_commit_count"].as_u64().unwrap(),
            "{}",
            case["id"]
        );
        if let Some(wanted) = expected.get("expected_upstream_response_model") {
            assert_eq!(model.as_deref(), wanted.as_str());
        }
        // transport_end is fixture metadata; this pure replay does not run sockets or timers.
        match expected["transport_end"].as_str().unwrap() {
            "clean_eof" => {}
            "disconnect" | "first_output_timeout" => {
                assert_eq!(commits, 0);
                assert_eq!(expected["expected_failover"], true);
            }
            other => panic!("unknown transport metadata {other}"),
        }
    }
    assert_eq!(total, 16);
}

#[test]
fn all_23_fixed_error_cases_apply_real_core_retry_status_policy() {
    let index = fixture::index();
    let adapter = adapter(Platform::Gemini);
    let mut total = 0;
    for case in index["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "error")
    {
        total += 1;
        let expected = fixture::value(case, "expectation.json");
        let meta = fixture::value(case, "headers.json");
        let settings = &expected["classifier_config"];
        let mut config = AccountsConfig {
            rate_limit_cooldown_secs: settings["rateLimitCooldownSecs"].as_u64().unwrap_or(17),
            server_error_cooldown_secs: 19,
            model_unavailable_cooldown_secs: 29,
            ..AccountsConfig::default()
        };
        if let Some(statuses) = settings.get("retryStatusCodes").and_then(Value::as_array) {
            config.retry_status_codes = statuses
                .iter()
                .map(|value| value.as_u64().unwrap() as u16)
                .collect();
            config.same_pool_retry_status_codes.clear();
        }
        let failure = super::errors::classify_external_error_with_adapter(
            adapter,
            StatusCode::from_u16(meta["status"].as_u64().unwrap() as u16).unwrap(),
            Bytes::from(fixture::bytes(case, "body.json")),
            fixture::headers(&meta),
            &config,
        );
        assert_eq!(
            adapter.error_classifier().route_error_type(&failure),
            expected["expected_class"].as_str().unwrap(),
            "{}",
            case["id"]
        );
        assert_eq!(
            failure.retryable,
            expected["retryable"].as_bool().unwrap(),
            "{}",
            case["id"]
        );
    }
    assert_eq!(total, 23);
}
