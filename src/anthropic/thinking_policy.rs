use super::types::{MessagesRequest, Thinking, ThinkingDisplay};
use crate::model::thinking_policy::{
    ThinkingBudgetDefault as Budget, ThinkingBudgetMode as BudgetMode,
    ThinkingComputationDefault as Computation, ThinkingDefaults, ThinkingDisplayDefault as Display,
    ThinkingMode, ThinkingOverrides, ThinkingPolicyConfig, ThinkingVisibility,
};
use bytes::Bytes;
use serde_json::{Value, json, value::RawValue};
use std::collections::BTreeMap;

fn official_computation(model: &str) -> Option<bool> {
    let (base, suffix) = super::model_capabilities::strip_model_compat_suffixes(model);
    if suffix {
        return Some(true);
    }
    let name = base.replace('.', "-");
    let belongs = |family: &str| name == family || name.starts_with(&format!("{family}-"));
    if [
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-fable-5",
        "claude-mythos-5",
    ]
    .iter()
    .any(|family| belongs(family))
    {
        return Some(true);
    }
    if [
        "claude-opus-4",
        "claude-sonnet-4",
        "claude-haiku-4",
        "claude-3",
    ]
    .iter()
    .any(|family| belongs(family))
    {
        return Some(false);
    }
    None
}

fn valid_type(thinking: &Option<Value>) -> Option<&str> {
    thinking
        .as_ref()?
        .get("type")?
        .as_str()
        .filter(|kind| matches!(*kind, "enabled" | "adaptive" | "disabled"))
}

fn enabled_value(model: &str) -> Value {
    if super::handlers::model_uses_adaptive_thinking(model) {
        json!({"type":"adaptive"})
    } else {
        json!({"type":"enabled"})
    }
}

fn replace_computation(thinking: &mut Option<Value>, model: &str, enabled: bool) {
    let mut value = thinking
        .as_ref()
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let kind = if enabled {
        enabled_value(model)
    } else {
        json!({"type":"disabled"})
    };
    value["type"] = kind["type"].clone();
    *thinking = Some(value);
}

fn controls(
    defaults: ThinkingDefaults,
    overrides: ThinkingOverrides,
    model: &str,
    max_tokens: i32,
    thinking: &mut Option<Value>,
    output: &mut Option<Value>,
) -> Result<(), String> {
    match overrides.mode {
        ThinkingMode::ForceOff => {
            replace_computation(thinking, model, false);
            if let Some(value) = output.as_mut().and_then(Value::as_object_mut) {
                value.remove("effort");
            }
        }
        ThinkingMode::ForceOn => {
            if !valid_type(thinking).is_some_and(|kind| kind != "disabled") {
                replace_computation(thinking, model, true);
            }
        }
        ThinkingMode::FollowUser if valid_type(thinking).is_none() => {
            let enabled = match defaults.computation {
                Computation::Preserve => None,
                Computation::Enabled => Some(true),
                Computation::Disabled => Some(false),
                Computation::Official => official_computation(model),
            };
            if let Some(enabled) = enabled {
                // Older models with no thinking field keep the protocol's disabled-by-default shape.
                if enabled
                    || thinking.as_ref().is_some_and(|v| !v.is_null())
                    || defaults.computation == Computation::Disabled
                {
                    replace_computation(thinking, model, enabled);
                }
            }
        }
        _ => {}
    }
    let kind = valid_type(thinking).map(str::to_owned);
    if let Some(value) = thinking.as_mut().and_then(Value::as_object_mut) {
        let manage_budget = overrides.mode != ThinkingMode::FollowUser
            || defaults.budget_tokens != Budget::Mode(BudgetMode::Preserve);
        if kind.as_deref() == Some("enabled") && manage_budget {
            let valid = value
                .get("budget_tokens")
                .and_then(Value::as_i64)
                .is_some_and(|n| n >= 1024 && n < i64::from(max_tokens));
            if !valid {
                if max_tokens <= 1024 {
                    return Err("Enabled thinking requires max_tokens greater than 1024".into());
                }
                let budget = match defaults.budget_tokens {
                    Budget::Tokens(tokens) => i64::from(tokens),
                    // The API requires an explicit budget; 1024 is its minimum, not an alleged official default.
                    _ => 1024,
                }
                .min(i64::from(max_tokens) - 1);
                value.insert("budget_tokens".into(), json!(budget));
            }
        } else if kind.as_deref().is_some_and(|kind| kind != "enabled") && manage_budget {
            value.remove("budget_tokens");
        }
        let display = match overrides.display {
            ThinkingVisibility::ForceShow => Some("summarized"),
            ThinkingVisibility::ForceHide => Some("omitted"),
            ThinkingVisibility::FollowUser => {
                let valid = value
                    .get("display")
                    .and_then(Value::as_str)
                    .is_some_and(|d| matches!(d, "summarized" | "omitted" | "updates"));
                if valid {
                    None
                } else {
                    match defaults.display {
                        Display::Preserve => None,
                        Display::Official => {
                            Some(ThinkingDisplay::default_for_model(model).as_str())
                        }
                        Display::Summarized => Some("summarized"),
                        Display::Omitted => Some("omitted"),
                        Display::Updates => Some("updates"),
                    }
                }
            }
        };
        if let Some(display) = display {
            value.insert("display".into(), json!(display));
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
    if super::request_facts::raw_thinking_controls_are_ambiguous(&Bytes::copy_from_slice(body))? {
        return Ok(None);
    }
    let (defaults, overrides) = config.effective(route, model);
    let fields_probe = super::request_facts::probe_raw_messages_body(&Bytes::copy_from_slice(body));
    if let Some(error) = fields_probe.scan_error() {
        return Err(error.to_string());
    }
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
    let original_thinking = thinking.clone();
    let original_output = output.clone();
    let max_tokens = fields
        .get("max_tokens")
        .and_then(|v| serde_json::from_str::<i32>(v.get()).ok())
        .unwrap_or_default();
    controls(
        defaults,
        overrides,
        model,
        max_tokens,
        &mut thinking,
        &mut output,
    )?;
    if defaults.display == Display::Preserve && overrides.display == ThinkingVisibility::FollowUser
    {
        if let Some(display) = thinking.as_ref().and_then(|v| v.get("display"))
            && !display.is_null()
            && !display
                .as_str()
                .is_some_and(|s| matches!(s, "summarized" | "omitted" | "updates"))
        {
            return Err("thinking.display is invalid and its default policy is preserve".into());
        }
    }
    if thinking == original_thinking && output == original_output {
        return Ok(None);
    }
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
    let (defaults, overrides) = config.effective(route, requested_model);
    let mut thinking = payload
        .thinking
        .as_ref()
        .map(|t| serde_json::to_value(t).expect("thinking serializes"));
    let mut output = payload
        .output_config
        .as_ref()
        .map(|o| serde_json::to_value(o).unwrap_or_default());
    controls(
        defaults,
        overrides,
        requested_model,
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

pub(crate) fn diagnostics(
    config: &ThinkingPolicyConfig,
    route: &str,
    model: &str,
    before: &Bytes,
    after: &Bytes,
) -> Value {
    let (defaults, overrides) = config.effective(route, model);
    let original = super::request_facts::raw_thinking_value(before)
        .ok()
        .flatten();
    let effective = super::request_facts::raw_thinking_value(after)
        .ok()
        .flatten();
    let valid = |field: &str, allowed: &[&str]| {
        original
            .as_ref()
            .and_then(|v| v.get(field))
            .and_then(Value::as_str)
            .is_some_and(|v| allowed.contains(&v))
    };
    let computation_source = if overrides.mode != ThinkingMode::FollowUser {
        "forced"
    } else if defaults.computation == Computation::Preserve {
        "preserved"
    } else if valid("type", &["enabled", "adaptive", "disabled"]) {
        "client"
    } else if defaults.computation == Computation::Official {
        "official_or_compatibility_default"
    } else {
        "configured_default"
    };
    let display_source = if overrides.display != ThinkingVisibility::FollowUser {
        "forced"
    } else if defaults.display == Display::Preserve {
        "preserved"
    } else if valid("display", &["summarized", "omitted", "updates"]) {
        "client"
    } else if defaults.display == Display::Official {
        "official_default"
    } else {
        "configured_default"
    };
    json!({"ruleId":config.resolve(route,model).map(|r| &r.id),"defaults":defaults,"overrides":overrides,
        "computationSource":computation_source,"displaySource":display_source,
        "thinkingPresent":effective.is_some(),"type":effective.as_ref().and_then(|v|v.get("type")).and_then(Value::as_str).filter(|v|matches!(*v,"enabled"|"adaptive"|"disabled")),
        "display":effective.as_ref().and_then(|v|v.get("display")).and_then(Value::as_str).filter(|v|matches!(*v,"summarized"|"omitted"|"updates")),
        "budgetTokens":effective.as_ref().and_then(|v|v.get("budget_tokens")).and_then(Value::as_i64)})
}

pub(crate) fn validate_target(
    requested_model: &str,
    config: &ThinkingPolicyConfig,
    route: &str,
    target: &str,
) -> Result<(), String> {
    if config.effective(route, requested_model).1.mode != ThinkingMode::ForceOff {
        return Ok(());
    }
    let target = target.replace('.', "-").to_ascii_lowercase();
    if [
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-fable-5",
        "claude-mythos-5",
    ]
    .iter()
    .any(|family| target == *family || target.starts_with(&format!("{family}-")))
    {
        return Err("The selected upstream model does not support disabling thinking".into());
    }
    Ok(())
}

/// Request-entry intent is reused after prompt injection and forced model materialization.
#[derive(Clone)]
pub(crate) struct ThinkingIntent {
    thinking: Option<Thinking>,
    effort: Option<String>,
    model: String,
}
impl ThinkingIntent {
    pub(crate) fn capture(payload: &MessagesRequest) -> Self {
        Self {
            thinking: payload.thinking.clone(),
            effort: payload
                .output_config
                .as_ref()
                .and_then(|v| v.effort.clone()),
            model: payload.model.clone(),
        }
    }
    pub(crate) fn restore(&self, payload: &mut MessagesRequest) {
        payload.thinking = self.thinking.clone();
        if self.effort.is_some() || payload.output_config.is_some() {
            payload
                .output_config
                .get_or_insert_with(Default::default)
                .effort = self.effort.clone();
        }
    }
    pub(crate) fn model(&self) -> &str {
        &self.model
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::thinking_policy::ThinkingPolicyRule;
    fn config(mode: ThinkingMode, display: ThinkingVisibility) -> ThinkingPolicyConfig {
        ThinkingPolicyConfig {
            rules: vec![ThinkingPolicyRule {
                id: "test".into(),
                mode,
                display,
                ..Default::default()
            }],
            ..Default::default()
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
            let input = serde_json::to_vec(&raw).unwrap();
            let rewritten = apply_raw(&input, &policy, "/cc", model)
                .unwrap()
                .unwrap_or_else(|| Bytes::from(input));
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
    fn rewrite(body: Value, policy: &ThinkingPolicyConfig) -> Value {
        let bytes = serde_json::to_vec(&body).unwrap();
        let rewritten = apply_raw(
            &bytes,
            policy,
            "/cc/v1/messages",
            body["model"].as_str().unwrap(),
        )
        .unwrap();
        rewritten
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap_or(body)
    }

    #[test]
    fn defaults_repair_only_invalid_fields_and_preserve_legal_updates() {
        let policy: ThinkingPolicyConfig = serde_json::from_value(json!({"defaults":{"computation":"enabled","display":"summarized","budgetTokens":3072}})).unwrap();
        let body = json!({"model":"claude-haiku-4-5","max_tokens":8192,"thinking":{"type":"enabled","budget_tokens":4096,"display":"updates"},"messages":[]});
        assert_eq!(rewrite(body.clone(), &policy), body);
        let repaired = rewrite(
            json!({"model":"claude-haiku-4-5","max_tokens":8192,"thinking":{"type":42,"display":"updates"},"messages":[]}),
            &policy,
        );
        assert_eq!(
            repaired["thinking"],
            json!({"type":"enabled","budget_tokens":3072,"display":"updates"})
        );
        let repaired = rewrite(
            json!({"model":"claude-haiku-4-5","max_tokens":8192,"thinking":{"type":"enabled","budget_tokens":"bad","display":17},"messages":[]}),
            &policy,
        );
        assert_eq!(
            repaired["thinking"],
            json!({"type":"enabled","budget_tokens":3072,"display":"summarized"})
        );
    }

    #[test]
    fn preserve_retains_missing_null_and_legal_fields_without_rewriting() {
        let policy: ThinkingPolicyConfig = serde_json::from_value(json!({"defaults":{"computation":"preserve","display":"preserve","budgetTokens":"preserve"}})).unwrap();
        for controls in [
            None,
            Some(Value::Null),
            Some(json!({"type":"adaptive","display":null})),
            Some(json!({"type":"enabled","budget_tokens":2048,"display":"updates"})),
        ] {
            let mut body = json!({"model":"claude-opus-5-5","max_tokens":8192,"messages":[]});
            if let Some(value) = controls {
                body["thinking"] = value;
            }
            let bytes = serde_json::to_vec(&body).unwrap();
            assert!(
                apply_raw(&bytes, &policy, "/cc", "claude-opus-5-5")
                    .unwrap()
                    .is_none()
            );
        }
        let body = br#"{"model":"claude-opus-5-5","max_tokens":8192,"thinking":{"type":"adaptive","display":99},"messages":[]}"#;
        assert!(
            apply_raw(body, &policy, "/cc", "claude-opus-5-5")
                .unwrap_err()
                .contains("preserve")
        );
    }

    #[test]
    fn force_controls_are_independent_and_keep_valid_budget_and_format() {
        let policy: ThinkingPolicyConfig =
            serde_json::from_value(json!({"overrides":{"mode":"force_on","display":"force_show"}}))
                .unwrap();
        let body = json!({"model":"claude-haiku-4-5","max_tokens":8192,"thinking":{"type":"enabled","budget_tokens":4096,"display":"updates"},"output_config":{"effort":"high","format":{"type":"json_schema"}},"messages":[]});
        let enabled = rewrite(body.clone(), &policy);
        assert_eq!(enabled["thinking"]["budget_tokens"], 4096);
        assert_eq!(enabled["thinking"]["display"], "summarized");
        let mut off = policy.clone();
        off.overrides.mode = ThinkingMode::ForceOff;
        let disabled = rewrite(body, &off);
        assert_eq!(disabled["thinking"]["type"], "disabled");
        assert!(disabled["thinking"].get("budget_tokens").is_none());
        assert!(disabled["output_config"].get("effort").is_none());
        assert_eq!(disabled["output_config"]["format"]["type"], "json_schema");
    }

    #[test]
    fn duplicate_controls_are_left_to_strict_validation() {
        for bytes in [br#"{"model":"claude-opus-5-5","max_tokens":8192,"thinking":{"type":"adaptive","type":"disabled"}}"#.as_slice(),br#"{"model":"claude-opus-5-5","max_tokens":8192,"thinking":{},"thinking":{}}"#.as_slice()] {
            assert!(apply_raw(bytes,&ThinkingPolicyConfig::default(),"/cc","claude-opus-5-5").unwrap().is_none());
        }
    }
    #[test]
    fn intent_restore_preserves_effort_if_later_shaping_removes_output_config() {
        let mut request: MessagesRequest = serde_json::from_value(json!({"model":"claude-sonnet-4-6","max_tokens":4096,"messages":[],"output_config":{"effort":"medium"}})).unwrap();
        let intent = ThinkingIntent::capture(&request);
        request.output_config = None;
        intent.restore(&mut request);
        assert_eq!(
            request.output_config.unwrap().effort.as_deref(),
            Some("medium")
        );
    }

    #[test]
    fn intent_restore_survives_target_mapping_without_enabling_absent_thinking() {
        let policy: ThinkingPolicyConfig = serde_json::from_value(json!({"defaults":{"computation":"preserve","display":"preserve","budgetTokens":"preserve"}})).unwrap();
        let mut request: MessagesRequest = serde_json::from_value(
            json!({"model":"claude-opus-5-5","max_tokens":4096,"messages":[]}),
        )
        .unwrap();
        let intent = ThinkingIntent::capture(&request);
        request.model = "claude-haiku-4-5".into();
        request.thinking = Some(Thinking {
            thinking_type: "enabled".into(),
            budget_tokens: 2048,
            display: Some(json!("omitted")),
        });
        intent.restore(&mut request);
        apply_parsed_for_model(&mut request, &policy, "/cc", intent.model()).unwrap();
        assert!(request.thinking.is_none());
    }
    #[test]
    fn forced_mapping_cannot_reopen_disabled_or_preserved_request() {
        let mut mapping = crate::model::forced_model_mapping::ForcedModelMappingConfig::default();
        mapping.enabled = true;
        mapping.default_target = "claude-haiku-4-5".into();
        mapping.default_thinking_enabled = true;
        for mode in ["follow_user", "force_off"] {
            let policy: ThinkingPolicyConfig=serde_json::from_value(json!({"defaults":{"computation":"preserve","display":"preserve","budgetTokens":"preserve"},"overrides":{"mode":mode,"display":"follow_user"}})).unwrap();
            let mut request: MessagesRequest=serde_json::from_value(json!({"model":"claude-opus-5-5","max_tokens":4096,"messages":[{"role":"user","content":"hello"}]})).unwrap();
            apply_parsed(&mut request, &policy, "/v1/messages").unwrap();
            let intent = ThinkingIntent::capture(&request);
            crate::anthropic::forced_model::apply_forced_mapping(&mut request, &mapping).unwrap();
            intent.restore(&mut request);
            apply_parsed_for_model(&mut request, &policy, "/v1/messages", intent.model()).unwrap();
            if mode == "force_off" {
                assert_eq!(request.thinking.unwrap().thinking_type, "disabled");
            } else {
                assert!(request.thinking.is_none());
            }
        }
    }
}
