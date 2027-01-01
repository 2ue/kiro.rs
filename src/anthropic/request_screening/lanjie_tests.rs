use super::*;
use serde_json::{Value, json};

fn sha(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}
fn rule(scope: &str, matcher: Value) -> ScreeningRule {
    serde_json::from_value(json!({
        "id":"fixture","name":"local","action":"block","matchType":"lanjie",
        "ignoreQuoted":false,"ignoreDiscussion":false,"ignoreNegated":false,
        "scopes":[scope],"windowChars":0,"lanjie":matcher
    }))
    .unwrap()
}

pub(in crate::anthropic) fn paired() -> ScreeningRule {
    rule(
        "system",
        json!({"unit":"message","match":"all","conditions":[],
        "source_sha256":sha("A\nB "),"require_current_user_sha256":sha("Task"),
        "fingerprint_protocol":"anthropic_messages"}),
    )
}
fn condition(s: &str) -> Value {
    json!({"type":"regex","case_sensitive":false,"value":s})
}
fn config(r: ScreeningRule) -> RequestScreeningConfig {
    RequestScreeningConfig {
        rules: vec![r],
        ..Default::default()
    }
}
fn check(rule: &ScreeningRule, body: Value) -> Result<bool, String> {
    inspect(
        body.to_string().as_bytes(),
        &config(rule.clone()),
        "/v1/messages",
        Some("test"),
        true,
    )
    .map(|hits| !hits.is_empty())
}
fn user(content: Value) -> Value {
    json!({"role":"user","content":content})
}

#[test]
fn lanjie_pair_uses_exact_single_original_sources_and_skips_tool_only_returns() {
    let r = paired();
    let system = json!([{"type":"text","text":"A","cache_control":{"type":"ephemeral"}},{"type":"text","text":"  "},{"type":"text","text":"B "}]);
    let task = user(json!("Task"));
    let tool = user(json!([{"type":"tool_result","content":"other"}]));
    let body = json!({"system":system,"messages":[task,tool]});
    assert_eq!(check(&r, body.clone()), Ok(true));
    let hit = inspect(
        body.to_string().as_bytes(),
        &config(r.clone()),
        "/v1/messages",
        None,
        true,
    )
    .unwrap();
    let audit = audit_metadata(&hit).to_string();
    assert!(!audit.contains("Task") && !audit.contains(&sha("Task")));
    for negative in [
        json!({"system":"A\nB","messages":[task]}),
        json!({"system":"A\nB ","messages":[user(json!("task"))]}),
        json!({"system":system,"messages":[task,user(json!("next"))]}),
        json!({"system":system,"messages":[{"role":"developer","content":"extra"},task]}),
        json!({"system":"A","messages":[{"role":"system","content":"B "},task]}),
        json!({"system":system,"messages":[task,user(json!([{"type":"image"}]))]}),
        json!({"system":system,"messages":[tool]}),
        json!({"system":system,"messages":[user(json!("VGFzaw=="))]}),
    ] {
        assert_eq!(check(&r, negative), Ok(false));
    }
    assert!(
        check(
            &r,
            json!({"system":system,"messages":[task,user(json!([{"type":"opaque"}]))]})
        )
        .is_err()
    );
    assert!(check(&r,json!({"system":system,"messages":[user(json!([{"type":"text","text":"Task","unknown":true}]))]})).is_err());
}

#[test]
fn lanjie_pair_validation_is_atomic_and_cannot_mix_normalizers() {
    let mut r = paired();
    let cfg = config(r.clone());
    cfg.validate().unwrap();
    let update = crate::model::request_screening::RequestScreeningUpdate(
        json!({"rules":[{"id":"fixture","lanjie":{"source_sha256":sha("other")}}]}),
    );
    assert!(update.merge_update(&cfg).is_err());
    r.lanjie
        .as_mut()
        .unwrap()
        .require_current_user_sha256
        .clear();
    assert!(config(r).validate().is_err());
    let mut r = paired();
    r.ignore_quoted = true;
    assert!(config(r).validate().is_err());
    let mut r = paired();
    r.lanjie.as_mut().unwrap().fingerprint_protocol = "chat".into();
    assert!(config(r).validate().is_err());
}

#[test]
fn lanjie_recent_task_boundary_includes_media_and_excludes_tools_and_assistant() {
    let mut r = rule(
        "user_history",
        json!({"unit":"message","match":"any","latest_user_history_only":true,
        "conditions":[condition("^prior$")],"require_current_user":[condition("^again$"),condition("^repeat$")]}),
    );
    let previous = user(json!("prior"));
    let task = user(json!("again"));
    let tool = user(json!([{"type":"tool_result","content":"again"}]));
    let assistant = json!({"role":"assistant","content":"again"});
    for messages in [
        json!([previous, assistant, task]),
        json!([previous, tool, assistant, user(json!("repeat")), tool]),
    ] {
        assert_eq!(check(&r, json!({"messages":messages})), Ok(true));
    }
    for messages in [
        json!([previous, task, user(json!("other"))]),
        json!([previous, assistant, tool]),
        json!([previous, user(json!("different")), task]),
        json!([previous, user(json!([{"type":"document"}])), task]),
        json!([user(json!("again")), previous, user(json!("discuss again"))]),
    ] {
        assert_eq!(check(&r, json!({"messages":messages})), Ok(false));
    }
    r.lanjie.as_mut().unwrap().require_current_user.clear();
    assert!(config(r).validate().is_err());
}

#[test]
fn lanjie_window_and_exceptions_cannot_merge_or_exempt_another_proof() {
    let mut r = rule(
        "current_user",
        json!({"unit":"message","match":"all",
        "conditions":[condition("red"),condition("blue")],"exceptions":[condition("quote red")],
        "not":[condition("omit")],"decode_base64":true}),
    );
    r.window_chars = 12;
    for (text, expected) in [
        ("red中文blue", true),
        ("redabcdefblue", false),
        ("quote red blue", false),
        ("quote red blue; red blue", true),
        ("red omitblue", false),
        ("decode cmVkIGJsdWU=", true),
        ("red decode Ymx1ZSAh", false),
    ] {
        assert_eq!(
            check(&r, json!({"messages":[user(json!(text))]})),
            Ok(expected),
            "{text}"
        );
    }
}

#[test]
fn lanjie_group_policy_requires_authenticated_key_and_unambiguous_header() {
    let mut r = paired();
    r.downstream_groups.insert("trusted".into(), vec![22]);
    let cfg = config(r);
    let body = br#"{"system":"A\nB ","messages":[{"role":"user","content":"Task"}]}"#;
    for (key, group, expected) in [
        ("other", Some(42), true),
        ("trusted", None, true),
        ("trusted", Some(42), false),
        ("trusted", Some(22), true),
    ] {
        assert_eq!(
            !inspect_scoped(body, &cfg, "/", Some(key), None, group, true)
                .unwrap()
                .is_empty(),
            expected
        );
    }
    let mut headers = http::HeaderMap::new();
    headers.insert("x-kiro-group-id", "22".parse().unwrap());
    assert_eq!(
        crate::anthropic::screening_identity::downstream_group(&headers),
        None
    );
    headers.insert("x-kiro-user-id", "7".parse().unwrap());
    assert_eq!(
        crate::anthropic::screening_identity::downstream_group(&headers),
        Some(22)
    );
    headers.append("x-kiro-group-id", "42".parse().unwrap());
    assert_eq!(
        crate::anthropic::screening_identity::downstream_group(&headers),
        None
    );
}

#[test]
fn lanjie_plain_exception_is_exact_and_cannot_exempt_a_second_turn_or_rule() {
    let mut r = ScreeningRule {
        id: "native".into(),
        name: "native".into(),
        action: ScreeningAction::Block,
        scopes: vec![ScreeningScope::CurrentUser],
        keyword_groups: vec![vec!["fixture".into()]],
        ignore_discussion: false,
        plain_user_exceptions: vec!["fixture review".into()],
        ..Default::default()
    };
    let t = user(json!("fixture review"));
    let body = json!({"messages":[t]});
    assert_eq!(check(&r, body.clone()), Ok(false));
    for changed in [
        json!({"messages":[t,t]}),
        json!({"system":"other","messages":[t]}),
        json!({"messages":[user(json!("fixture review + another"))]}),
        json!({"messages":[t],"tools":[{"name":"echo"}]}),
    ] {
        assert_eq!(check(&r, changed), Ok(true));
    }
    let mut cfg = config(r.clone());
    r.plain_user_exceptions.clear();
    r.id = "second".into();
    cfg.rules.push(r);
    let hits = inspect(body.to_string().as_bytes(), &cfg, "/", None, true).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].rule, "second");
}
