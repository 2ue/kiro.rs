use super::*;
use crate::common::contracts::protocol_account::ProtocolHeaderProfile;

fn account(base_url: &str, auth: ProtocolAuth) -> ProtocolAccountView<'_> {
    ProtocolAccountView {
        base_url,
        api_key: Some("account-key"),
        auth,
        header_profile: ProtocolHeaderProfile::Generic,
        append_beta_query: false,
    }
}

fn pairs(url: &Url) -> BTreeMap<String, String> {
    url.query_pairs().into_owned().collect()
}

#[test]
fn url_examples_match_versions_and_trailing_slashes() {
    for (base, version, expected) in [
        (
            "https://g.example",
            "v1beta",
            "https://g.example/v1beta/models/m:generateContent",
        ),
        (
            "https://g.example/gemini/v1beta",
            "v1",
            "https://g.example/gemini/v1beta/models/m:generateContent",
        ),
        (
            "https://g.example/gemini/V1///",
            "v1beta",
            "https://g.example/gemini/V1/models/m:generateContent",
        ),
        (
            "https://g.example/v1betax/",
            "v1",
            "https://g.example/v1betax/v1/models/m:generateContent",
        ),
        (
            "https://g.example/g%20relay/V1BETA///?x=1#remove",
            "v1",
            "https://g.example/g%20relay/V1BETA/models/m:generateContent?x=1",
        ),
    ] {
        let url = build_request_url(
            account(base, ProtocolAuth::Bearer),
            version,
            "m",
            "generateContent",
            &[],
            false,
        )
        .unwrap();
        assert_eq!(url.as_str(), expected);
    }
}

#[test]
fn mapped_model_is_one_rfc3986_encoded_path_segment() {
    let url = build_request_url(
        account("https://g.example/p", ProtocolAuth::GoogleApiKeyHeader),
        "v1beta",
        "vendor/a b:c%2F?#+雪",
        "generateContent",
        &[],
        false,
    )
    .unwrap();
    assert_eq!(
        url.path(),
        "/p/v1beta/models/vendor%2Fa%20b%3Ac%252F%3F%23%2B%E9%9B%AA:generateContent"
    );
    assert_eq!(url.path_segments().unwrap().count(), 4);
    assert_eq!(url.fragment(), None);
    assert_eq!(url.query(), None);
    for model in [".", ".."] {
        assert!(
            build_request_url(
                account("https://g.example", ProtocolAuth::Bearer),
                "v1",
                model,
                "generateContent",
                &[],
                false
            )
            .unwrap()
            .path()
            .ends_with(&format!("/{model}:generateContent"))
        );
    }
}

#[test]
fn query_merge_is_last_value_wins_and_never_uses_downstream_key_or_alt() {
    let query = vec![
        ("tenant".into(), "b".into()),
        ("tenant".into(), "c".into()),
        ("key".into(), "downstream-secret".into()),
        ("alt".into(), "json".into()),
        ("trace".into(), "x+y z&=".into()),
    ];
    let url = build_request_url(
        account(
            "https://g.example/p?tenant=old&tenant=a&key=base&alt=json&keep=1",
            ProtocolAuth::ApiKeyQuery,
        ),
        "v1beta",
        "m",
        "streamGenerateContent",
        &query,
        true,
    )
    .unwrap();
    assert_eq!(
        pairs(&url),
        BTreeMap::from([
            ("alt".into(), "sse".into()),
            ("keep".into(), "1".into()),
            ("key".into(), "account-key".into()),
            ("tenant".into(), "c".into()),
            ("trace".into(), "x+y z&=".into()),
        ])
    );
    assert_eq!(
        url.query_pairs()
            .filter(|(name, _)| name == "tenant")
            .count(),
        1
    );
    assert!(!url.as_str().contains("downstream-secret"));
}

#[test]
fn base_query_key_and_alt_are_preserved_for_non_stream_header_auth() {
    let query = vec![
        ("key".into(), "downstream-secret".into()),
        ("alt".into(), "sse".into()),
    ];
    let url = build_request_url(
        account(
            "https://g.example?key=base-key&alt=json",
            ProtocolAuth::GoogleApiKeyHeader,
        ),
        "v1",
        "m",
        "generateContent",
        &query,
        false,
    )
    .unwrap();
    assert_eq!(
        pairs(&url),
        BTreeMap::from([
            ("alt".into(), "json".into()),
            ("key".into(), "base-key".into())
        ])
    );
    let url = build_request_url(
        account("https://g.example", ProtocolAuth::Bearer),
        "v1",
        "m",
        "generateContent",
        &query,
        false,
    )
    .unwrap();
    assert_eq!(url.query(), None);
}

#[test]
fn model_discovery_uses_v1beta_without_a_model_or_action_segment() {
    let url =
        build_models_url(account("https://g.example/g///", ProtocolAuth::ApiKeyQuery)).unwrap();
    assert_eq!(url.path(), "/g/v1beta/models");
    assert_eq!(pairs(&url)["key"], "account-key");
    assert_eq!(url.query_pairs().count(), 1);
}

#[test]
fn all_auth_methods_use_account_secret_and_query_key_stays_out_of_headers() {
    for auth in [
        ProtocolAuth::GoogleApiKeyHeader,
        ProtocolAuth::ApiKeyQuery,
        ProtocolAuth::Bearer,
    ] {
        let mut filtered = HeaderMap::new();
        filtered.insert(
            "authorization",
            HeaderValue::from_static("Bearer downstream"),
        );
        filtered.insert("x-api-key", HeaderValue::from_static("downstream"));
        filtered.insert("x-goog-api-key", HeaderValue::from_static("downstream"));
        filtered.insert("x-client-trace", HeaderValue::from_static("preserve"));
        let view = account("https://g.example", auth);
        let mut headers = GeminiUpstreamRequest
            .headers(view, &HeaderMap::new(), filtered, true)
            .unwrap();
        let url = build_request_url(view, "v1", "m", "generateContent", &[], false).unwrap();
        assert_eq!(headers["x-client-trace"], "preserve");
        assert!(!headers.contains_key("x-api-key"));
        assert!(!headers.contains_key("anthropic-version"));
        assert!(!headers.contains_key("x-goog-api-client"));
        match auth {
            ProtocolAuth::GoogleApiKeyHeader => {
                assert_eq!(headers["x-goog-api-key"], "account-key");
                assert!(headers["x-goog-api-key"].is_sensitive());
                assert!(!headers.contains_key("authorization"));
                assert!(!pairs(&url).contains_key("key"));
            }
            ProtocolAuth::Bearer => {
                assert_eq!(headers["authorization"], "Bearer account-key");
                assert!(headers["authorization"].is_sensitive());
                assert!(!headers.contains_key("x-goog-api-key"));
                assert!(!pairs(&url).contains_key("key"));
            }
            ProtocolAuth::ApiKeyQuery => {
                assert!(!headers.contains_key("authorization"));
                assert!(!headers.contains_key("x-goog-api-key"));
                assert_eq!(pairs(&url)["key"], "account-key");
            }
            ProtocolAuth::ApiKeyHeader => unreachable!(),
        }
        let body = Bytes::from_static(br#" { "contents": [] } "#);
        assert_eq!(
            GeminiUpstreamRequest.finalize(view, &mut headers, body.clone()),
            body
        );
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        GeminiUpstreamRequest.finalize(view, &mut headers, body);
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
    }
}

#[test]
fn malformed_account_configuration_has_no_secret_in_failures() {
    for base in [
        "not a url?key=private-value",
        "mailto:private-value@example.com",
        "ftp://g.example",
    ] {
        let error = build_models_url(account(base, ProtocolAuth::Bearer)).unwrap_err();
        assert_eq!(
            error.auto_disable_reason.as_deref(),
            Some("misconfigured_endpoint")
        );
        assert!(!format!("{error:?}").contains("private-value"));
    }
    let mut view = account("https://g.example", ProtocolAuth::ApiKeyHeader);
    assert!(account_headers(view, HeaderMap::new()).is_err());
    view.auth = ProtocolAuth::GoogleApiKeyHeader;
    view.api_key = Some("private-value\ninvalid");
    let error = account_headers(view, HeaderMap::new()).unwrap_err();
    assert!(!format!("{error:?}").contains("private-value"));
    for key in [None, Some("")] {
        view.api_key = key;
        assert!(account_headers(view, HeaderMap::new()).is_err());
    }
}

#[test]
fn request_context_is_required_and_mismatched_action_is_rejected() {
    let view = account("https://g.example", ProtocolAuth::Bearer);
    assert!(
        GeminiUpstreamRequest
            .url(
                view,
                ProtocolPreparePolicy {
                    protocol_error_cooldown_secs: 9
                }
            )
            .is_err()
    );
    for (version, action, stream) in [
        ("v2", "generateContent", false),
        ("v1", "unknown", false),
        ("v1", "streamGenerateContent", false),
        ("v1", "generateContent", true),
    ] {
        assert_eq!(
            build_request_url(view, version, "m", action, &[], stream)
                .unwrap_err()
                .status,
            Some(StatusCode::BAD_REQUEST)
        );
    }
}

#[test]
fn body_mapping_changes_only_the_existing_top_level_string_value_bytes() {
    let before = Bytes::from_static(br#" { "contents" : [{"parts":[{"text":"literal \"model\"", "model":"nested"}]}], "mo\u0064el" : "old", "cachedContent" : "cachedContents/keep", "fileData":{"fileUri":"gs://keep"}, "n":1.2300e+4, "unicode":"\u96ea" }
"#);
    let expected = Bytes::from_static(br#" { "contents" : [{"parts":[{"text":"literal \"model\"", "model":"nested"}]}], "mo\u0064el" : "models/new", "cachedContent" : "cachedContents/keep", "fileData":{"fileUri":"gs://keep"}, "n":1.2300e+4, "unicode":"\u96ea" }
"#);
    assert_eq!(
        GeminiUpstreamRequest
            .prepare_body(&before, Some("old"), Some("new"))
            .unwrap(),
        expected
    );
}

#[test]
fn body_passthrough_never_adds_or_changes_unmapped_or_non_string_model() {
    for raw in [
        br#" {} "#.as_slice(),
        br#"{"contents":[],"nested":{"model":"old"}}"#,
        br#"{"model":null,"n":1.2000}"#,
        br#"{"model":7}"#,
        br#"{"model":{},"contents":[]}"#,
        br#"{"model":["old"]}"#,
    ] {
        let body = Bytes::copy_from_slice(raw);
        assert_eq!(
            prepare_body(&body, Some("old"), Some("new"))
                .unwrap()
                .as_ptr(),
            body.as_ptr()
        );
    }
    let body = Bytes::from_static(br#"{ "model" : "old", "n": 1.2000 }"#);
    for models in [
        (Some("old"), Some("old")),
        (Some("old"), None),
        (None, None),
    ] {
        assert_eq!(
            prepare_body(&body, models.0, models.1).unwrap().as_ptr(),
            body.as_ptr()
        );
    }
}

#[test]
fn duplicate_model_keys_follow_last_top_level_value_without_touching_earlier_bytes() {
    let body = Bytes::from_static(br#"{"model":"shadow","model":"old","nested":{"model":"old"}}"#);
    assert_eq!(
        prepare_body(&body, Some("old"), Some("new")).unwrap(),
        Bytes::from_static(br#"{"model":"shadow","model":"models/new","nested":{"model":"old"}}"#)
    );
    let body = Bytes::from_static(br#"{"model":"shadow","model":null}"#);
    assert_eq!(prepare_body(&body, Some("old"), Some("new")).unwrap(), body);
}

#[test]
fn rewritten_model_uses_json_string_escaping_without_reencoding_other_bytes() {
    let body = Bytes::from_static(br#"{"model":"old","n":1e0}"#);
    let mapped = "a\"\\雪";
    let expected = format!(
        "{{\"model\":{},\"n\":1e0}}",
        serde_json::to_string(&format!("models/{mapped}")).unwrap()
    );
    assert_eq!(
        prepare_body(&body, Some("old"), Some(mapped))
            .unwrap()
            .as_ref(),
        expected.as_bytes()
    );
}

#[test]
fn invalid_or_non_object_bodies_are_bad_requests_even_when_no_mapping_is_needed() {
    for raw in [
        b"[]".as_slice(),
        b"null",
        b"true",
        b"1",
        b"\"text\"",
        b"{",
        b"{} trailing",
        b"{\"x\":}",
        b"{\"x\":1,}",
    ] {
        let error = prepare_body(&Bytes::copy_from_slice(raw), None, None).unwrap_err();
        assert_eq!(error.status, Some(StatusCode::BAD_REQUEST));
        assert!(!error.retryable);
    }
}
