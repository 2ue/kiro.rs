use super::*;
use crate::common::contracts::protocol_account::{ProtocolAuth, ProtocolHeaderProfile};

fn account(auth: ProtocolAuth) -> ProtocolAccountView<'static> {
    ProtocolAccountView {
        base_url: "https://g.example/G/V1///?tenant=one&key=old",
        api_key: Some("account-key"),
        auth,
        header_profile: ProtocolHeaderProfile::Generic,
        append_beta_query: false,
    }
}

#[test]
fn probe_url_and_headers_support_all_three_authentication_methods() {
    for auth in [
        ProtocolAuth::GoogleApiKeyHeader,
        ProtocolAuth::ApiKeyQuery,
        ProtocolAuth::Bearer,
    ] {
        let account = account(auth);
        let url = request_url(account, Some("mapped/model")).unwrap();
        assert_eq!(url.path(), "/G/V1/models/mapped%2Fmodel:generateContent");
        let discovered = request_url(account, None).unwrap();
        assert_eq!(discovered.path(), "/G/V1/models");
        let headers = headers(account).unwrap();
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(headers[header::ACCEPT], "application/json");
        assert_eq!(
            url.query_pairs().find(|(name, _)| name == "key").unwrap().1,
            if auth == ProtocolAuth::ApiKeyQuery {
                "account-key"
            } else {
                "old"
            }
        );
        assert_eq!(
            headers.contains_key("authorization"),
            auth == ProtocolAuth::Bearer
        );
        assert_eq!(
            headers.contains_key("x-goog-api-key"),
            auth == ProtocolAuth::GoogleApiKeyHeader
        );
    }
    assert_eq!(
        request_url(account(ProtocolAuth::Bearer), Some(" models/Foo "))
            .unwrap()
            .path(),
        "/G/V1/models/foo:generateContent"
    );
}

#[test]
fn probe_body_and_response_use_generation_protocol_and_skip_thoughts() {
    let (method, body) = test_body("ping \"quoted\"");
    assert_eq!(method, Method::POST);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "contents":[{"role":"user","parts":[{"text":"ping \"quoted\""}]}],
            "generationConfig":{"maxOutputTokens":8}
        })
    );
    assert_eq!(
        parse_test_response(
            r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"private"},{"text":"  hello"},{"functionCall":{"name":"tool"}},{"text":" world  "}]}},{"content":{"parts":[{"text":"other"}]}}]}"#
        ),
        Some("hello world".into())
    );
    for raw in [
        "not json",
        "{}",
        r#"{"candidates":[]}"#,
        r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"private"}]}}]}"#,
    ] {
        assert_eq!(parse_test_response(raw), None);
    }
}

#[test]
fn discovery_only_accepts_text_generation_models_and_deduplicates_ids() {
    let response = json!({"models":[
        {"name":"models/a","supportedGenerationMethods":["generateContent"]},
        {"name":"models/a","supportedGenerationMethods":["countTokens","generateContent"]},
        {"name":"models/embedding","supportedGenerationMethods":["embedContent"]},
        {"name":"models/no-methods"},
        {"name":"models/","supportedGenerationMethods":["generateContent"]},
        {"name":"tunedModels/tune","supportedGenerationMethods":["generateContent"]},
        {"name":"b","supportedGenerationMethods":["generateContent"]}
    ]})
    .to_string();
    assert_eq!(parse_discovered(&response), vec!["a", "b"]);
    assert!(parse_discovered("not json").is_empty());
    assert!(parse_discovered(r#"{"data":[{"id":"a"}]}"#).is_empty());
}
