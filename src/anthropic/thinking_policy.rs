use super::types::{MessagesRequest, Thinking};
use crate::model::thinking_policy::{
    ThinkingMode, ThinkingPolicyConfig, ThinkingPolicyRule, ThinkingVisibility,
};
use bytes::Bytes;
use serde_json::{Value, json, value::RawValue};
use std::collections::BTreeMap;

fn controls(
    rule: &ThinkingPolicyRule,
    model: &str,
    max_tokens: i32,
    thinking: &mut Option<Value>,
    output: &mut Option<Value>,
) -> Result<(), String> {
    let (base, suffix_thinking) = super::model_capabilities::strip_model_compat_suffixes(model);
    let modern_default = [
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-fable-",
        "claude-mythos-",
    ]
    .iter()
    .any(|prefix| base.starts_with(prefix));
    let explicit_effort = output
        .as_ref()
        .is_some_and(|value| value.get("effort").is_some());
    let show_existing_default = rule.display == ThinkingVisibility::ForceShow
        && thinking.is_none()
        && (suffix_thinking || modern_default || explicit_effort);
    match rule.mode {
        ThinkingMode::FollowUser if !show_existing_default => {}
        ThinkingMode::ForceOn | ThinkingMode::FollowUser => {
            let adaptive = super::handlers::model_uses_adaptive_thinking(model);
            let mut value = if adaptive {
                json!({"type":"adaptive"})
            } else {
                if max_tokens <= 1024 {
                    return Err(
                        "Forced thinking requires max_tokens greater than 1024 for this model"
                            .into(),
                    );
                }
                json!({"type":"enabled","budget_tokens":20_000.min(max_tokens-1)})
            };
            if let Some(display) = thinking.as_ref().and_then(|v| v.get("display")) {
                value["display"] = display.clone();
            }
            *thinking = Some(value);
        }
        ThinkingMode::ForceOff => {
            *thinking = Some(json!({"type":"disabled"}));
            if let Some(value) = output.as_mut().and_then(Value::as_object_mut) {
                value.remove("effort");
            }
            if output
                .as_ref()
                .is_some_and(|v| v.as_object().is_some_and(|o| o.is_empty()))
            {
                *output = None;
            }
        }
    }
    if let Some(value) = thinking.as_mut().filter(|v| v.is_object()) {
        match rule.display {
            ThinkingVisibility::FollowUser => {}
            ThinkingVisibility::ForceShow => value["display"] = json!("summarized"),
            ThinkingVisibility::ForceHide => value["display"] = json!("omitted"),
        }
    }
    Ok(())
}

pub(crate) fn apply_raw(
    body: &[u8],
    config: &ThinkingPolicyConfig,
    route: &str,
    model: &str,
) -> Result<Option<Bytes>, String> {
    let Some(rule) = config.resolve(route, model) else {
        return Ok(None);
    };
    if rule.mode == ThinkingMode::FollowUser && rule.display == ThinkingVisibility::FollowUser {
        return Ok(None);
    }
    // Only top-level controls are decoded; messages and tools retain their raw JSON.
    let mut fields: BTreeMap<String, Box<RawValue>> =
        serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let mut thinking = fields
        .get("thinking")
        .map(|v| serde_json::from_str(v.get()))
        .transpose()
        .map_err(|e| e.to_string())?;
    let mut output = fields
        .get("output_config")
        .map(|v| serde_json::from_str(v.get()))
        .transpose()
        .map_err(|e| e.to_string())?;
    let max_tokens = fields
        .get("max_tokens")
        .and_then(|v| serde_json::from_str::<i32>(v.get()).ok())
        .unwrap_or_default();
    controls(rule, model, max_tokens, &mut thinking, &mut output)?;
    for (key, value) in [("thinking", thinking), ("output_config", output)] {
        if let Some(value) = value {
            fields.insert(
                key.into(),
                RawValue::from_string(value.to_string()).map_err(|e| e.to_string())?,
            );
        } else {
            fields.remove(key);
        }
    }
    serde_json::to_vec(&fields)
        .map(|v| Some(Bytes::from(v)))
        .map_err(|e| e.to_string())
}

// Applied again after branch-specific materialization so forced mapping cannot reopen a disabled request.
pub(crate) fn apply_parsed(
    payload: &mut MessagesRequest,
    config: &ThinkingPolicyConfig,
    route: &str,
) -> Result<(), String> {
    let model = payload.model.clone();
    apply_parsed_for_model(payload, config, route, &model)
}

pub(crate) fn apply_parsed_for_model(
    payload: &mut MessagesRequest,
    config: &ThinkingPolicyConfig,
    route: &str,
    requested_model: &str,
) -> Result<(), String> {
    let Some(rule) = config.resolve(route, requested_model) else {
        return Ok(());
    };
    let mut thinking = payload.thinking.as_ref().map(
        |t| json!({"type":t.thinking_type,"budget_tokens":t.budget_tokens,"display":t.display}),
    );
    let mut output = payload
        .output_config
        .as_ref()
        .map(|o| serde_json::to_value(o).unwrap_or_default());
    controls(
        rule,
        &payload.model,
        payload.max_tokens,
        &mut thinking,
        &mut output,
    )?;
    payload.thinking = thinking
        .map(serde_json::from_value::<Thinking>)
        .transpose()
        .map_err(|e| e.to_string())?;
    payload.output_config = output
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(mode: ThinkingMode, display: ThinkingVisibility) -> ThinkingPolicyConfig {
        ThinkingPolicyConfig {
            rules: vec![ThinkingPolicyRule {
                id: "test".into(),
                mode,
                display,
                ..Default::default()
            }],
        }
    }
    #[test]
    fn thinking_policy_visibility_preserves_computation_defaults_when_controls_absent() {
        let policy = config(ThinkingMode::FollowUser, ThinkingVisibility::ForceShow);
        for (model, enabled) in [
            ("claude-haiku-4-5", false),
            ("claude-sonnet-5-5", true),
            ("claude-haiku-4-5-thinking", true),
        ] {
            let raw = json!({"model":model,"max_tokens":4096,"messages":[{"role":"user","content":"hello"}]});
            let rewritten = apply_raw(&serde_json::to_vec(&raw).unwrap(), &policy, "/cc", model)
                .unwrap()
                .unwrap();
            let value: Value = serde_json::from_slice(&rewritten).unwrap();
            assert_eq!(value.get("thinking").is_some(), enabled);
            if enabled {
                assert_eq!(value["thinking"]["display"], "summarized");
            }
        }
        let mut parsed: MessagesRequest = serde_json::from_value(json!({"model":"claude-haiku-4-5","max_tokens":4096,"messages":[{"role":"user","content":"hello"}],"thinking":{"type":"adaptive"}})).unwrap();
        let mut policy = config(ThinkingMode::ForceOff, ThinkingVisibility::FollowUser);
        policy.rules[0].model = "claude-opus-*".into();
        apply_parsed_for_model(&mut parsed, &policy, "/cc", "claude-opus-5-5").unwrap();
        assert_eq!(parsed.thinking.unwrap().thinking_type, "disabled");
    }

    #[test]
    fn thinking_policy_raw_and_parsed_dual_tristate_matrix() {
        for model in ["claude-sonnet-4-6", "claude-haiku-4-5-thinking"] {
            for mode in [
                ThinkingMode::FollowUser,
                ThinkingMode::ForceOn,
                ThinkingMode::ForceOff,
            ] {
                for display in [
                    ThinkingVisibility::FollowUser,
                    ThinkingVisibility::ForceShow,
                    ThinkingVisibility::ForceHide,
                ] {
                    let body = json!({"model":model,"max_tokens":4096,"messages":[{"role":"user","content":"hello"}],"thinking":{"type":"disabled","display":"omitted"},"output_config":{"effort":"high","format":{"type":"json_schema"}}});
                    let policy = config(mode, display);
                    let bytes = serde_json::to_vec(&body).unwrap();
                    let rewritten = apply_raw(&bytes, &policy, "/cc/v1/messages", model)
                        .unwrap()
                        .unwrap_or_else(|| Bytes::from(bytes));
                    let value: Value = serde_json::from_slice(&rewritten).unwrap();
                    assert_eq!(value["messages"], body["messages"]);
                    assert_eq!(
                        value["output_config"]["format"],
                        body["output_config"]["format"]
                    );
                    if mode == ThinkingMode::ForceOff {
                        assert_eq!(value["thinking"]["type"], "disabled");
                        assert!(value["output_config"].get("effort").is_none());
                    }
                    if mode == ThinkingMode::ForceOn {
                        assert_ne!(value["thinking"]["type"], "disabled");
                    }
                    if display == ThinkingVisibility::ForceHide {
                        assert_eq!(value["thinking"]["display"], "omitted");
                    }
                    if display == ThinkingVisibility::ForceShow {
                        assert_eq!(value["thinking"]["display"], "summarized");
                    }
                    let mut parsed: MessagesRequest = serde_json::from_slice(&rewritten).unwrap();
                    apply_parsed(&mut parsed, &policy, "/cc/v1/messages").unwrap();
                    assert_eq!(
                        parsed.thinking.as_ref().unwrap().thinking_type,
                        value["thinking"]["type"].as_str().unwrap()
                    );
                }
            }
        }
        let raw = br#"{ "messages" : [{"role":"user","content":"hello"}],"model":"test","max_tokens":32 }"#;
        assert!(
            apply_raw(raw, &ThinkingPolicyConfig::default(), "/cc", "test")
                .unwrap()
                .is_none()
        );
        assert!(
            apply_raw(
                raw,
                &config(ThinkingMode::ForceOn, ThinkingVisibility::FollowUser),
                "/cc",
                "test"
            )
            .is_err()
        );
    }
}
