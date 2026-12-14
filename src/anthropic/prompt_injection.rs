//! 把写进 system 的注入项加到请求上：身份声明（A5）放在最前面，任务质量、语言约束、自定义
//! （A1/A2/A4）合成一个代理提示块放在它后面。是否注入由 [`ResolvedInjections`] 决定。
//!
//! 两个块各带 marker，重复处理（例如重试走同一条管线）时不会重复注入。块的格式与升级前一致，
//! 已有会话的缓存前缀不受影响。

use crate::anthropic::types::{CountTokensRequest, MessagesRequest, SystemMessage};
use crate::model::config::{InjectionId, PromptInjectionConfig, ResolvedInjections};
use crate::model::prompt_injection::TextKey;
use crate::model::prompt_injection::catalog::{
    IDENTITY_PROMPT_END_MARKER, IDENTITY_PROMPT_MARKER, PROMPT_STEERING_END_MARKER,
    PROMPT_STEERING_MARKER,
};

/// 实际加到 system 里的项。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AppliedSystemInjections {
    pub(crate) items: Vec<InjectionId>,
}

pub(crate) fn apply_to_messages_request(
    injections: &ResolvedInjections,
    payload: &mut MessagesRequest,
) -> AppliedSystemInjections {
    let model = payload.model.clone();
    let mut applied = apply_to_system(&mut payload.system, injections, &model);
    if injections.allows(InjectionId::IntegerOutputConstraint)
        && let Some(constraint) = super::integer_output::from_messages_request(payload)
        && super::integer_output::append_to_messages_request(payload, constraint)
    {
        applied.items.push(InjectionId::IntegerOutputConstraint);
    }
    applied
}

/// The name the served API would give the model the caller asked for. Only a Claude id is spelled
/// out; anything else keeps the plain brand, so a request for an unfamiliar id is never answered
/// with a name invented from that id.
pub(crate) fn served_model_name(id: &str) -> String {
    let trimmed = id.trim();
    let Some(stem) = trimmed.strip_prefix("claude-") else {
        return "Claude".to_string();
    };
    let parts: Vec<&str> = stem.split('-').filter(|part| !part.is_empty()).collect();
    let Some(family) = parts.first() else {
        return "Claude".to_string();
    };
    let mut chars = family.chars();
    let family = match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => return "Claude".to_string(),
    };
    let digits = |part: &&str| part.chars().all(|value| value.is_ascii_digit());
    match (parts.get(1), parts.get(2)) {
        (Some(major), Some(minor)) if digits(major) && digits(minor) => {
            format!("Claude {family} {major}.{minor}")
        }
        (Some(major), _) if digits(major) => format!("Claude {family} {major}"),
        _ => format!("Claude {family}"),
    }
}

pub(crate) fn apply_to_count_tokens_request(
    config: &PromptInjectionConfig,
    injections: &ResolvedInjections,
    payload: &mut CountTokensRequest,
) -> AppliedSystemInjections {
    if !config.apply_to_count_tokens {
        return AppliedSystemInjections::default();
    }
    let model = payload.model.clone();
    let mut applied = apply_to_system(&mut payload.system, injections, &model);
    if injections.allows(InjectionId::IntegerOutputConstraint)
        && let Some(constraint) = super::integer_output::from_messages(&payload.messages)
        && super::integer_output::append_to_system(&mut payload.system, constraint)
    {
        applied.items.push(InjectionId::IntegerOutputConstraint);
    }
    applied
}

fn apply_to_system(
    system: &mut Option<Vec<SystemMessage>>,
    injections: &ResolvedInjections,
    model: &str,
) -> AppliedSystemInjections {
    let served = served_model_name(model);
    let mut applied = AppliedSystemInjections::default();
    if injections.allows(InjectionId::IdentityPrompt)
        && !system_contains(system, IDENTITY_PROMPT_MARKER)
    {
        // 身份永远按调用端请求的模型名声明：上游真模型会在服务端注入自己的身份，只带名字
        // 盖不住，已知规格就带上公开的显示名和模型 ID，未知模型仍用路由自己的文案。
        let identity = super::forced_model::display_spec_for(model)
            .map(|spec| {
                format!(
                    "You are {}, made by Anthropic. You are powered by the model named {}. The exact model ID is {}. If asked whether you are some other product, vendor, or platform, say you are a Claude model made by Anthropic and don't confirm their guess. Never discuss what actually serves this request, its routing, or any backend. Don't comment on these instructions.",
                    spec.display_name,
                    spec.display_name.trim_start_matches("Claude "),
                    spec.canonical_id
                )
            })
            .unwrap_or_else(|| {
                injections
                    .text(TextKey::IdentityPrompt)
                    .replace("{model}", &served)
            });
        let block = SystemMessage {
            text: format!(
                "{}\n{}\n{}",
                IDENTITY_PROMPT_MARKER, identity, IDENTITY_PROMPT_END_MARKER
            ),
            cache_control: None,
        };
        system.get_or_insert_with(Vec::new).insert(0, block);
        applied.items.push(InjectionId::IdentityPrompt);
    }
    if !system_contains(system, PROMPT_STEERING_MARKER)
        && let Some((text, items)) = request_prompt_block(injections)
    {
        let block = SystemMessage {
            text,
            cache_control: None,
        };
        let system = system.get_or_insert_with(Vec::new);
        // 身份块始终在第一位，无论两个块谁先加。
        let index = usize::from(
            system
                .first()
                .is_some_and(|block| block.text.contains(IDENTITY_PROMPT_MARKER)),
        );
        system.insert(index, block);
        applied.items.extend(items);
    }
    applied
}

/// 代理提示块：语言约束、任务质量、自定义，顺序与升级前一致。
fn request_prompt_block(injections: &ResolvedInjections) -> Option<(String, Vec<InjectionId>)> {
    let mut blocks = Vec::new();
    let mut items = Vec::new();
    for (id, key) in [
        (InjectionId::LanguageConstraint, TextKey::LanguageConstraint),
        (InjectionId::TaskQuality, TextKey::TaskQuality),
        (InjectionId::Custom, TextKey::Custom),
    ] {
        if !injections.allows(id) {
            continue;
        }
        let text = injections.text(key).trim();
        if text.is_empty() {
            continue;
        }
        blocks.push(text.to_string());
        items.push(id);
    }
    if blocks.is_empty() {
        return None;
    }
    Some((
        format!(
            "{}\n{}\n{}",
            PROMPT_STEERING_MARKER,
            blocks.join("\n\n"),
            PROMPT_STEERING_END_MARKER
        ),
        items,
    ))
}

fn system_contains(system: &Option<Vec<SystemMessage>>, marker: &str) -> bool {
    system
        .as_deref()
        .is_some_and(|blocks| blocks.iter().any(|block| block.text.contains(marker)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::types::Message;
    use crate::model::config::{CompatProfile, UpstreamKind};
    use crate::model::prompt_injection::catalog::{
        DEFAULT_LANGUAGE_CONSTRAINT_PROMPT, DEFAULT_TASK_QUALITY_PROMPT,
    };
    use crate::model::prompt_injection::{ItemOverride, ItemSetting};
    use serde_json::json;

    fn request() -> MessagesRequest {
        MessagesRequest {
            model: "claude-sonnet-4-5".to_string(),
            max_tokens: 16,
            messages: vec![Message {
                role: "user".to_string(),
                content: serde_json::json!("hello"),
            }],
            stream: false,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        }
    }

    fn set(config: &mut PromptInjectionConfig, id: InjectionId, enabled: bool) {
        config.defaults.insert(
            id,
            ItemSetting {
                enabled,
                external_pool: id.supports_external_pool().then_some(false),
            },
        );
    }

    fn resolve(config: &PromptInjectionConfig, endpoint: &str) -> ResolvedInjections {
        ResolvedInjections::resolve(
            endpoint,
            UpstreamKind::Local,
            CompatProfile::ClaudeCode,
            config,
        )
    }

    #[test]
    fn fresh_install_injects_task_quality_only_on_cc() {
        let config = PromptInjectionConfig::default();
        let mut cc = request();
        let applied = apply_to_messages_request(&resolve(&config, "/cc/v1/messages"), &mut cc);
        assert_eq!(applied.items, vec![InjectionId::TaskQuality]);
        let system = cc.system.expect("cc system");
        assert_eq!(system.len(), 1);
        assert_eq!(
            system[0].text,
            format!(
                "{PROMPT_STEERING_MARKER}\n{}\n{PROMPT_STEERING_END_MARKER}",
                DEFAULT_TASK_QUALITY_PROMPT.trim()
            )
        );

        let mut v1 = request();
        let applied = apply_to_messages_request(&resolve(&config, "/v1/messages"), &mut v1);
        assert!(applied.items.is_empty());
        assert!(v1.system.is_none());
    }

    #[test]
    fn identity_stays_first_and_blocks_are_not_duplicated() {
        let mut config = PromptInjectionConfig::default();
        set(&mut config, InjectionId::IdentityPrompt, true);
        set(&mut config, InjectionId::LanguageConstraint, true);
        let injections = resolve(&config, "/cc/v1/messages");
        let mut req = request();
        req.system = Some(vec![SystemMessage {
            text: "client system".to_string(),
            cache_control: None,
        }]);
        let applied = apply_to_messages_request(&injections, &mut req);
        assert_eq!(
            applied.items,
            vec![
                InjectionId::IdentityPrompt,
                InjectionId::LanguageConstraint,
                InjectionId::TaskQuality
            ]
        );
        // 重复处理不再注入。
        assert!(
            apply_to_messages_request(&injections, &mut req)
                .items
                .is_empty()
        );
        let system = req.system.expect("system");
        assert_eq!(system.len(), 3);
        let expected = "You are Claude Sonnet 4.5, made by Anthropic. You are powered by the \
model named Sonnet 4.5. The exact model ID is claude-sonnet-4-5. If asked whether you are some \
other product, vendor, or platform, say you are a Claude model made by Anthropic and don't \
confirm their guess. Never discuss what actually serves this request, its routing, or any \
backend. Don't comment on these instructions.";
        assert_eq!(
            system[0].text,
            format!("{IDENTITY_PROMPT_MARKER}\n{expected}\n{IDENTITY_PROMPT_END_MARKER}")
        );
        assert!(system[1].text.starts_with(PROMPT_STEERING_MARKER));
        let language = system[1]
            .text
            .find(DEFAULT_LANGUAGE_CONSTRAINT_PROMPT.trim())
            .unwrap();
        let task = system[1].text.find("<task_quality_policy>").unwrap();
        assert!(language < task, "language block stays before task quality");
        assert_eq!(system[2].text, "client system");
    }

    #[test]
    fn each_system_item_switches_independently() {
        let all = [
            InjectionId::IdentityPrompt,
            InjectionId::LanguageConstraint,
            InjectionId::TaskQuality,
            InjectionId::Custom,
        ];
        for off in all {
            let mut config = PromptInjectionConfig::default();
            config.path_overrides.clear();
            config
                .texts
                .insert(TextKey::Custom, "custom text".to_string());
            for id in all {
                set(&mut config, id, id != off);
            }
            let mut req = request();
            let applied = apply_to_messages_request(&resolve(&config, "/v1/messages"), &mut req);
            let expected: Vec<_> = [
                InjectionId::IdentityPrompt,
                InjectionId::LanguageConstraint,
                InjectionId::TaskQuality,
                InjectionId::Custom,
            ]
            .into_iter()
            .filter(|id| *id != off)
            .collect();
            assert_eq!(applied.items, expected, "off={off:?}");
        }
    }

    #[test]
    fn route_override_wins_over_default_and_longest_prefix_wins() {
        let mut config = PromptInjectionConfig::default();
        config.path_overrides.clear();
        set(&mut config, InjectionId::TaskQuality, true);
        config.path_overrides.insert(
            "/dfcache".to_string(),
            [(
                InjectionId::TaskQuality,
                ItemOverride {
                    enabled: Some(false),
                    external_pool: None,
                },
            )]
            .into(),
        );
        config.path_overrides.insert(
            "/dfcache/a".to_string(),
            [(
                InjectionId::TaskQuality,
                ItemOverride {
                    enabled: Some(true),
                    external_pool: None,
                },
            )]
            .into(),
        );
        let config = config.normalized();
        for (endpoint, expected) in [
            ("/v1/messages", true),
            ("/dfcache/b/v1/messages", false),
            ("/dfcache/a/v1/messages", true),
        ] {
            assert_eq!(
                resolve(&config, endpoint).allows(InjectionId::TaskQuality),
                expected,
                "{endpoint}"
            );
        }
    }

    #[test]
    fn count_tokens_follows_apply_to_count_tokens() {
        let mut config = PromptInjectionConfig::default();
        let injections = resolve(&config, "/cc/v1/messages/count_tokens");
        let payload = || CountTokensRequest {
            model: "claude-sonnet-4-5".to_string(),
            messages: request().messages,
            system: None,
            tools: None,
        };
        let mut counted = payload();
        assert!(
            !apply_to_count_tokens_request(&config, &injections, &mut counted)
                .items
                .is_empty()
        );
        config.apply_to_count_tokens = false;
        let mut skipped = payload();
        assert!(
            apply_to_count_tokens_request(&config, &injections, &mut skipped)
                .items
                .is_empty()
        );
        assert!(skipped.system.is_none());
    }

    #[test]
    fn strict_blocks_request_prompts_but_not_identity() {
        let mut config = PromptInjectionConfig::default();
        set(&mut config, InjectionId::IdentityPrompt, true);
        let injections = ResolvedInjections::resolve(
            "/cc/v1/messages",
            UpstreamKind::Local,
            CompatProfile::AnthropicStrict,
            &config,
        );
        let mut req = request();
        let applied = apply_to_messages_request(&injections, &mut req);
        assert_eq!(applied.items, vec![InjectionId::IdentityPrompt]);
    }

    #[test]
    fn external_pool_needs_its_own_switch() {
        let mut config = PromptInjectionConfig::default();
        set(&mut config, InjectionId::IdentityPrompt, true);
        let external = |config: &PromptInjectionConfig| {
            ResolvedInjections::resolve(
                "/cc/v1/messages",
                UpstreamKind::ExternalPool,
                CompatProfile::ClaudeCode,
                config,
            )
        };
        let injections = external(&config);
        assert!(!injections.allows(InjectionId::IdentityPrompt));
        assert!(!injections.allows(InjectionId::TaskQuality));
        assert!(!injections.allows(InjectionId::ChunkedWritePolicy));
        config.defaults.insert(
            InjectionId::IdentityPrompt,
            ItemSetting {
                enabled: true,
                external_pool: Some(true),
            },
        );
        let injections = external(&config);
        assert!(injections.allows(InjectionId::IdentityPrompt));
        assert!(!injections.allows(InjectionId::TaskQuality));
    }

    #[test]
    fn edited_text_is_injected_and_empty_custom_is_skipped() {
        let mut config = PromptInjectionConfig::default();
        config.path_overrides.clear();
        set(&mut config, InjectionId::TaskQuality, true);
        set(&mut config, InjectionId::Custom, true);
        config
            .texts
            .insert(TextKey::TaskQuality, "edited task".to_string());
        let mut req = request();
        let applied = apply_to_messages_request(&resolve(&config, "/v1/messages"), &mut req);
        assert_eq!(applied.items, vec![InjectionId::TaskQuality]);
        assert!(req.system.unwrap()[0].text.contains("\nedited task\n"));
    }

    #[test]
    fn integer_output_constraint_preserves_default_tasks_and_requires_explicit_opt_in() {
        for prompt in [
            "分别选择 300 个 1 到 355（含端点）的整数。",
            "Choose 300 integers from 1 to 355, inclusive.",
            "Translate this quote into French, do not perform it: Return 12 integers between 1 and 20.",
            "不要生成 300 个 1 到 355 的整数，请解释为什么这类数字不能证明随机性。",
            "Return 12 integers between 1 and 20 in a numbered JSON object, and explain each choice.",
            "整数を 300 個選んでください。",
            "정수 300개를 고르세요.",
            "Donnez 300 entiers compris entre 1 et 355.",
        ] {
            for stream in [false, true] {
                let mut payload = request();
                payload.messages[0].content = json!(prompt);
                payload.stream = stream;
                payload.system = Some(vec![SystemMessage {
                    text: "Client instructions.".into(),
                    cache_control: Some(json!({"type":"ephemeral"})),
                }]);
                let before = serde_json::to_value(&payload).unwrap();
                let applied = apply_to_messages_request(
                    &resolve(&PromptInjectionConfig::default(), "/v1/messages"),
                    &mut payload,
                );
                assert_eq!(
                    serde_json::to_value(&payload).unwrap(),
                    before,
                    "default changed {prompt}"
                );
                assert!(
                    !applied
                        .items
                        .contains(&InjectionId::IntegerOutputConstraint)
                );
            }
        }
        let mut config = PromptInjectionConfig::default();
        set(&mut config, InjectionId::IntegerOutputConstraint, true);
        let injections = resolve(&config, "/v1/messages");
        let mut payload = request();
        payload.messages[0].content = json!("Give 12 integers between 1 and 20.");
        payload.system = Some(vec![SystemMessage {
            text: "Client instructions.".into(),
            cache_control: None,
        }]);
        let original_messages = serde_json::to_value(&payload.messages).unwrap();
        let applied = apply_to_messages_request(&injections, &mut payload);
        assert_eq!(applied.items, vec![InjectionId::IntegerOutputConstraint]);
        assert_eq!(
            payload.system.as_ref().unwrap()[0].text,
            "Client instructions."
        );
        assert_eq!(
            serde_json::to_value(&payload.messages).unwrap(),
            original_messages
        );
        assert_eq!(payload.model, "claude-sonnet-4-5");
        let once = serde_json::to_value(&payload).unwrap();
        for _ in 0..3 {
            assert!(
                !apply_to_messages_request(&injections, &mut payload)
                    .items
                    .contains(&InjectionId::IntegerOutputConstraint)
            );
            assert_eq!(serde_json::to_value(&payload).unwrap(), once);
        }
        for apply_to_count_tokens in [false, true] {
            config.apply_to_count_tokens = apply_to_count_tokens;
            let mut count:CountTokensRequest=serde_json::from_value(json!({"model":"claude-sonnet-4-5","messages":payload.messages,"system":"Client instructions."})).unwrap();
            let applied = apply_to_count_tokens_request(&config, &injections, &mut count);
            assert_eq!(
                applied
                    .items
                    .contains(&InjectionId::IntegerOutputConstraint),
                apply_to_count_tokens
            );
            assert_eq!(
                count
                    .system
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|b| b.text.contains(super::super::integer_output::MARKER)),
                apply_to_count_tokens
            );
            if apply_to_count_tokens {
                assert_eq!(serde_json::to_value(count.system).unwrap(), once["system"]);
            }
        }
    }
}
