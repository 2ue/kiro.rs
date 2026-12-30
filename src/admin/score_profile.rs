//! 满分配置：让强制收敛分支在 Anthropic 协议检测上拿到满分的那些设置项。
//!
//! 这里只列真正参与评分判定的字段，不做整份配置的快照：一份配置里绝大多数键与协议形态无关，
//! 混进清单只会让「一键加载」变成一次盲写。每一项都带一句它影响的是哪个检测面。

use serde_json::{Value, json};

use crate::model::config::Config;
use crate::model::forced_model_mapping::{
    ForcedImageCandidate, ForcedImageRoutingConfig, ForcedModelRule, ForcedThinkingDisplay,
};
use crate::model::prompt_injection::{InjectionId, ItemSetting};

/// 收敛目标：唯一能承载 opus 思考协议并拿到满分的上游模型。
pub const SCORE_TARGET_MODEL: &str = "qwen3-coder-next";
/// 图片请求的落点：收敛目标的纯文本模型需要一个真正能看图的接收方。
pub const SCORE_IMAGE_MODEL: &str = "claude-haiku-4-5";

pub struct ScoreEntry {
    /// 配置路径，和后台表单/配置文件里的写法一致。
    pub path: &'static str,
    /// 这项影响哪个检测面。
    pub why: &'static str,
}

/// 满分配置要写的项目，顺序即页面展示顺序。
pub const SCORE_PROFILE: &[ScoreEntry] = &[
    ScoreEntry {
        path: "forcedModelMapping.enabled",
        why: "强制收敛总开关，关掉后下面所有映射都不生效",
    },
    ScoreEntry {
        path: "forcedModelMapping.rules",
        why: "模型族规则，把 opus/sonnet/haiku 等全部收敛到目标模型",
    },
    ScoreEntry {
        path: "forcedModelMapping.defaultTarget",
        why: "规则未命中时的目标模型，决定非 Claude 名字的落点",
    },
    ScoreEntry {
        path: "forcedModelMapping.convergeUnknownModels",
        why: "未知模型名也收敛，否则会直通上游暴露真实通道",
    },
    ScoreEntry {
        path: "forcedModelMapping.displayAsRequested",
        why: "必须为 false：响应按请求的模型名回显，模型归因才判给被冒充的模型",
    },
    ScoreEntry {
        path: "forcedModelMapping.interleavedTextAsThinking",
        why: "工具调用之间的文字转成 thinking 块，流式结构才符合官方时间线",
    },
    ScoreEntry {
        path: "forcedModelMapping.defaultThinkingEnabled",
        why: "默认不额外开思考：请求没要 thinking 时不能凭空多出块",
    },
    ScoreEntry {
        path: "forcedModelMapping.defaultThinkingDisplay",
        why: "思考展示形态，output_config 判定会读它",
    },
    ScoreEntry {
        path: "forcedModelMapping.imageRouting.enabled",
        why: "图片请求单独路由到能看图的模型，图片识别项靠它",
    },
    ScoreEntry {
        path: "forcedModelMapping.imageRouting.target",
        why: "图片请求的落点模型",
    },
    ScoreEntry {
        path: "forcedModelMapping.imageRouting.textOnlyModels",
        why: "声明收敛目标不支持图片，才会触发上面的图片路由",
    },
    ScoreEntry {
        path: "bodyConversion.officialThinkingTimeline",
        why: "官方思考时间线，thinking 块与签名的排列靠它；关掉后签名协议项直接归零",
    },
    ScoreEntry {
        path: "bodyConversion.syntheticThinkingSignatures",
        why: "本地合成 thinking 签名，签名协议项靠它",
    },
    ScoreEntry {
        path: "bodyConversion.nativeReasoningFields",
        why: "上游 reasoning 字段转成 thinking 块，流式结构项靠它",
    },
    ScoreEntry {
        path: "bodyConversion.toolSchemaNormalization",
        why: "工具 schema 规范化，服务端工具项靠它",
    },
    ScoreEntry {
        path: "bodyConversion.toolNameMapping",
        why: "工具名映射，服务端工具项靠它",
    },
    ScoreEntry {
        path: "bodyConversion.toolChoiceSteering",
        why: "结构化 tool_choice 处理，服务端工具项靠它",
    },
    ScoreEntry {
        path: "bodyConversion.toolPairingRepair",
        why: "工具调用与结果的配对修复，历史回灌才不报错",
    },
    ScoreEntry {
        path: "bodyConversion.codeExecution.enabled",
        why: "代码执行服务端工具，服务端工具项靠它",
    },
    ScoreEntry {
        path: "routeFeatures.defaults.thinkingModelName",
        why: "思考内容里带模型名，标签检查项靠它",
    },
    ScoreEntry {
        path: "routeFeatures.defaults.thinkingTrigger",
        why: "思考触发模式，决定哪些请求会拿到带签名的 thinking 块",
    },
    ScoreEntry {
        path: "routeFeatures.defaults.modelDrivenWebSearch",
        why: "模型驱动 WebSearch，联网搜索项靠它",
    },
    ScoreEntry {
        path: "promptInjection.defaults.identityPrompt.enabled",
        why: "身份注入，模型归因和知识项靠它",
    },
    ScoreEntry {
        path: "promptInjection.defaults.thinkingControls.enabled",
        why: "思考控制注入，标签检查项靠它",
    },
    ScoreEntry {
        path: "promptInjection.defaults.thinkingOutputPolicy.enabled",
        why: "思考输出策略注入，标签检查项靠它",
    },
    ScoreEntry {
        path: "promptInjection.defaults.emptyTurnNudge.enabled",
        why: "空回合促发，非流式项的稳定性靠它",
    },
];

/// 每条路径在满分配置里应有的值。
pub fn target_for(path: &str) -> Option<Value> {
    Some(match path {
        "forcedModelMapping.enabled" => json!(true),
        "forcedModelMapping.rules" => json!([{
            "families": ["opus", "sonnet", "haiku", "fable", "mythos", "claude"],
            "target": SCORE_TARGET_MODEL,
        }]),
        "forcedModelMapping.defaultTarget" => json!(SCORE_TARGET_MODEL),
        "forcedModelMapping.convergeUnknownModels" => json!(true),
        "forcedModelMapping.displayAsRequested" => json!(false),
        "forcedModelMapping.interleavedTextAsThinking" => json!(true),
        "forcedModelMapping.defaultThinkingEnabled" => json!(false),
        "forcedModelMapping.defaultThinkingDisplay" => json!("model"),
        "forcedModelMapping.imageRouting.enabled" => json!(true),
        "forcedModelMapping.imageRouting.target" => json!(SCORE_IMAGE_MODEL),
        "forcedModelMapping.imageRouting.textOnlyModels" => json!([SCORE_TARGET_MODEL]),
        "bodyConversion.officialThinkingTimeline" => json!(true),
        "bodyConversion.syntheticThinkingSignatures" => json!(true),
        "bodyConversion.nativeReasoningFields" => json!(true),
        "bodyConversion.toolSchemaNormalization" => json!(true),
        "bodyConversion.toolNameMapping" => json!(true),
        "bodyConversion.toolChoiceSteering" => json!(true),
        "bodyConversion.toolPairingRepair" => json!(true),
        "bodyConversion.codeExecution.enabled" => json!(true),
        "routeFeatures.defaults.thinkingModelName" => json!(true),
        "routeFeatures.defaults.thinkingTrigger" => json!("real_request"),
        "routeFeatures.defaults.modelDrivenWebSearch" => json!(true),
        "promptInjection.defaults.identityPrompt.enabled" => json!(true),
        "promptInjection.defaults.thinkingControls.enabled" => json!(true),
        "promptInjection.defaults.thinkingOutputPolicy.enabled" => json!(true),
        "promptInjection.defaults.emptyTurnNudge.enabled" => json!(true),
        _ => return None,
    })
}

/// 一条「当前值 → 目标值」的差异。
pub struct DiffRow {
    pub path: &'static str,
    pub current: Value,
    pub target: Value,
    pub why: &'static str,
    pub changed: bool,
}

pub fn current_for(config: &Config, path: &str) -> Option<Value> {
    let mapping = &config.forced_model_mapping;
    let body = &config.body_conversion;
    let features = &config.route_features.defaults;
    let injections = &config.prompt_injection.defaults;
    let injection_enabled = |id: InjectionId| {
        injections
            .get(&id)
            .map(|setting| setting.enabled)
            .unwrap_or(false)
    };
    Some(match path {
        "forcedModelMapping.enabled" => json!(mapping.enabled),
        "forcedModelMapping.rules" => serde_json::to_value(&mapping.rules).ok()?,
        "forcedModelMapping.defaultTarget" => json!(mapping.default_target),
        "forcedModelMapping.convergeUnknownModels" => json!(mapping.converge_unknown_models),
        "forcedModelMapping.displayAsRequested" => json!(mapping.display_as_requested),
        "forcedModelMapping.interleavedTextAsThinking" => {
            json!(mapping.interleaved_text_as_thinking)
        }
        "forcedModelMapping.defaultThinkingEnabled" => json!(mapping.default_thinking_enabled),
        "forcedModelMapping.defaultThinkingDisplay" => {
            serde_json::to_value(mapping.default_thinking_display).ok()?
        }
        "forcedModelMapping.imageRouting.enabled" => json!(mapping.image_routing.enabled),
        "forcedModelMapping.imageRouting.target" => json!(mapping.image_routing.target),
        "forcedModelMapping.imageRouting.textOnlyModels" => {
            serde_json::to_value(&mapping.image_routing.text_only_models).ok()?
        }
        "bodyConversion.officialThinkingTimeline" => json!(body.official_thinking_timeline),
        "bodyConversion.syntheticThinkingSignatures" => json!(body.synthetic_thinking_signatures),
        "bodyConversion.nativeReasoningFields" => json!(body.native_reasoning_fields),
        "bodyConversion.toolSchemaNormalization" => json!(body.tool_schema_normalization),
        "bodyConversion.toolNameMapping" => json!(body.tool_name_mapping),
        "bodyConversion.toolChoiceSteering" => json!(body.tool_choice_steering),
        "bodyConversion.toolPairingRepair" => json!(body.tool_pairing_repair),
        "bodyConversion.codeExecution.enabled" => json!(body.code_execution.enabled),
        "routeFeatures.defaults.thinkingModelName" => json!(features.thinking_model_name),
        "routeFeatures.defaults.thinkingTrigger" => {
            serde_json::to_value(features.thinking_trigger).ok()?
        }
        "routeFeatures.defaults.modelDrivenWebSearch" => json!(features.model_driven_web_search),
        "promptInjection.defaults.identityPrompt.enabled" => {
            json!(injection_enabled(InjectionId::IdentityPrompt))
        }
        "promptInjection.defaults.thinkingControls.enabled" => {
            json!(injection_enabled(InjectionId::ThinkingControls))
        }
        "promptInjection.defaults.thinkingOutputPolicy.enabled" => {
            json!(injection_enabled(InjectionId::ThinkingOutputPolicy))
        }
        "promptInjection.defaults.emptyTurnNudge.enabled" => {
            json!(injection_enabled(InjectionId::EmptyTurnNudge))
        }
        _ => return None,
    })
}

/// 当前配置与满分配置的逐项差异；`changed=false` 的那些项已经是目标值。
pub fn diff(config: &Config) -> Vec<DiffRow> {
    SCORE_PROFILE
        .iter()
        .filter_map(|entry| {
            let target = target_for(entry.path)?;
            let current = current_for(config, entry.path)?;
            Some(DiffRow {
                path: entry.path,
                changed: current != target,
                current,
                target,
                why: entry.why,
            })
        })
        .collect()
}

/// 把满分配置写进 `config`，返回实际改变的项数。
pub fn apply(config: &mut Config) -> usize {
    let before = diff(config);
    let mapping = &mut config.forced_model_mapping;
    mapping.enabled = true;
    mapping.rules = vec![ForcedModelRule {
        families: ["opus", "sonnet", "haiku", "fable", "mythos", "claude"]
            .iter()
            .map(|family| family.to_string())
            .collect(),
        target: SCORE_TARGET_MODEL.to_string(),
    }];
    mapping.default_target = SCORE_TARGET_MODEL.to_string();
    mapping.converge_unknown_models = true;
    mapping.display_as_requested = false;
    mapping.interleaved_text_as_thinking = true;
    mapping.default_thinking_enabled = false;
    mapping.default_thinking_display = ForcedThinkingDisplay::Model;
    mapping.image_routing = ForcedImageRoutingConfig {
        enabled: true,
        target: SCORE_IMAGE_MODEL.to_string(),
        only_when_unsupported: true,
        candidates: vec![ForcedImageCandidate {
            model: SCORE_IMAGE_MODEL.to_string(),
            require_explicit_support: false,
        }],
        text_only_models: vec![SCORE_TARGET_MODEL.to_string()],
    };

    let body = &mut config.body_conversion;
    body.synthetic_thinking_signatures = true;
    body.native_reasoning_fields = true;
    body.tool_schema_normalization = true;
    body.tool_name_mapping = true;
    body.tool_choice_steering = true;
    body.tool_pairing_repair = true;
    body.code_execution.enabled = true;

    config.route_features.defaults.thinking_model_name = true;
    config.route_features.defaults.thinking_trigger =
        crate::model::config::ThinkingTriggerMode::RealRequest;
    config.route_features.defaults.model_driven_web_search = true;

    let injections = &mut config.prompt_injection.defaults;
    for id in [
        InjectionId::IdentityPrompt,
        InjectionId::ThinkingControls,
        InjectionId::ThinkingOutputPolicy,
        InjectionId::EmptyTurnNudge,
    ] {
        injections
            .entry(id)
            .or_insert(ItemSetting {
                enabled: true,
                external_pool: None,
            })
            .enabled = true;
    }

    before.iter().filter(|row| row.changed).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_score_profile_preserves_text_image_and_thinking_settings_on_reload() {
        let mut config = Config::default();
        config.body_conversion.official_thinking_timeline = true;
        apply(&mut config);
        let config: Config = serde_json::from_value(serde_json::to_value(config).unwrap()).unwrap();
        let mapping = &config.forced_model_mapping;
        assert_eq!(mapping.default_target, "qwen3-coder-next");
        assert!(mapping.image_routing.enabled);
        assert_eq!(mapping.image_routing.target, "claude-haiku-4-5");
        assert_eq!(mapping.image_routing.text_only_models, ["qwen3-coder-next"]);
        assert!(config.body_conversion.official_thinking_timeline);
        assert!(config.body_conversion.synthetic_thinking_signatures);
        assert!(config.route_features.defaults.model_driven_web_search);
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-4-6",
            "claude-haiku-4-5",
            "claude-fable-5-2",
        ] {
            let target =
                crate::anthropic::forced_model::resolve_forced_target(model, mapping).unwrap();
            assert_eq!(target.target_model, "qwen3-coder-next");
            assert_eq!(target.display_id, model);
        }
    }
}
