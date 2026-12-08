use super::*;

/// Gemini 的模型名只去掉资源名前缀 `models/`、转小写，不展开任何别名或版本。
/// 请求模型的放行与映射在 `models/g1_catalog_tests.rs` 里按平台测。
#[test]
fn gemini_names_are_normalized_without_aliases_or_versions() {
    assert_eq!(normalize(" models/GEMINI-4-Carbon "), "gemini-4-carbon");
    for requested in [
        "gemini-2.0-pro",
        "gemini-4-carbon-thinking",
        "gemini-4-carbon-001",
        "sonnet",
    ] {
        assert_eq!(normalize(requested), requested);
    }
    assert_eq!(normalize("  "), "");
    assert_eq!(normalize("models/"), "");
}

/// 官方已弃用、但接口没有下线、请求会被自动转到新模型的旧文本模型 ID。
const DEPRECATED_BUT_ROUTED: [&str; 5] = [
    "gemini-4-argon",
    "gemini-3.7-flash",
    "gemini-3.5-flash",
    "gemini-2.5-pro",
    "gemini-2.5-flash",
];

/// 图像生成模型（输出图像和文字，走 generateContent）。
const IMAGE_MODELS: [&str; 6] = [
    "gemini-nano-banana-3",
    "gemini-nano-banana-2.1",
    "gemini-3.1-flash-image",
    "gemini-3.1-flash-lite-image",
    "gemini-3-pro-image",
    "gemini-2.5-flash-image",
];

#[test]
fn seed_catalog_lists_official_gemini_models_and_locks_platform_and_source() {
    let seed = GeminiModelRules.seed_models();
    assert_eq!(seed.len(), 21);
    assert!(seed.iter().all(|item| item.platform == Platform::Gemini));
    assert!(
        seed.iter()
            .all(|item| item.source.as_deref() == Some(SEED_SOURCE))
    );
    // 已弃用的旧 ID 放行但默认不对外列出，其余默认列出。
    for item in &seed {
        assert_eq!(
            item.listed,
            !DEPRECATED_BUT_ROUTED.contains(&item.model.as_str()),
            "{} 的默认“列出”不对",
            item.model
        );
    }
    // id 已归一（小写、去 models/ 前缀）且唯一
    assert!(seed.iter().all(|item| item.model == normalize(&item.model)));
    let ids: std::collections::BTreeSet<_> = seed.iter().map(|item| item.model.clone()).collect();
    assert_eq!(ids.len(), seed.len());
    for required in [
        "gemini-4-carbon",
        "gemini-4-neon",
        "gemini-4-hydrogen",
        "gemini-3.8-flash",
        "gemini-3.6-flash",
        "gemini-3.5-flash-lite",
        "gemini-3.1-flash-lite",
        "gemini-3.1-pro-preview",
        "gemini-3-flash-preview",
        "gemini-2.5-flash-lite",
    ] {
        assert!(ids.contains(required), "seed 缺少 {required}");
    }
    for required in DEPRECATED_BUT_ROUTED.iter().chain(IMAGE_MODELS.iter()) {
        assert!(ids.contains(*required), "seed 缺少 {required}");
    }
    // 官方已经下线的不内置。
    for dropped in [
        "gemini-2.0-flash",
        "gemini-2.0-flash-lite",
        "gemini-3-pro-preview",
        "gemini-3.1-flash-lite-preview",
        "imagen-4.0-generate",
    ] {
        assert!(!ids.contains(dropped), "seed 不应含 {dropped}");
    }
    // 不混入 Claude 模型，不含别名，也不含 Live / TTS / 向量 / 转写等走别的协议的专用模型
    assert!(seed.iter().all(|item| item.model.starts_with("gemini-")));
    assert!(seed.iter().all(|item| {
        !["live", "tts", "embedding", "transcribe", "latest", "omni"]
            .iter()
            .any(|kind| item.model.contains(kind))
    }));
    // 图像模型：上下文比文本模型小得多，不支持缓存。
    for model in IMAGE_MODELS {
        let item = seed.iter().find(|item| item.model == model).unwrap();
        assert_eq!(item.supports_prompt_caching, Some(false), "{model}");
        assert!(item.max_input_tokens.unwrap() <= 131_072, "{model}");
        assert!(
            item.supported_input_types
                .iter()
                .any(|kind| kind == "IMAGE")
        );
    }
    let lite_image = seed
        .iter()
        .find(|item| item.model == "gemini-3.1-flash-lite-image")
        .unwrap();
    assert_eq!(lite_image.display_name, "Nano Banana 2 Lite");
    assert_eq!(lite_image.max_input_tokens, Some(65_536));
    assert_eq!(lite_image.max_output_tokens, Some(4_096));
    // 已弃用的文本模型和在列的文本模型同样的上下限。
    for model in DEPRECATED_BUT_ROUTED {
        let item = seed.iter().find(|item| item.model == model).unwrap();
        assert_eq!(item.max_input_tokens, Some(1_048_576), "{model}");
        assert_eq!(item.max_output_tokens, Some(65_536), "{model}");
        assert_eq!(item.supports_prompt_caching, Some(true), "{model}");
    }
    let carbon = seed
        .iter()
        .find(|item| item.model == "gemini-4-carbon")
        .expect("gemini-4-carbon present");
    assert_eq!(carbon.display_name, "Gemini 4 Carbon");
    assert_eq!(carbon.max_input_tokens, Some(1_048_576));
    assert_eq!(carbon.max_output_tokens, Some(65_536));
    // 输入类型非空且为大写目录标记
    assert!(
        seed.iter()
            .all(|item| !item.supported_input_types.is_empty())
    );
    assert!(
        carbon
            .supported_input_types
            .iter()
            .any(|kind| kind == "TEXT")
    );
    // 账号测试的默认模型取第一个：必须是免费层也能用的日常档。
    assert_eq!(seed[0].model, "gemini-4-hydrogen");
}

#[test]
fn static_fallback_lists_the_same_models_as_the_seed_file() {
    let key = |item: &ModelCapabilityItem| {
        (
            item.model.clone(),
            item.display_name.clone(),
            item.max_input_tokens,
            item.max_output_tokens,
            item.supports_prompt_caching,
            item.supported_input_types.clone(),
            item.listed,
        )
    };
    let seed: Vec<_> = GeminiModelRules.seed_models().iter().map(key).collect();
    let fallback: Vec<_> = static_seed_models().iter().map(key).collect();
    assert_eq!(seed, fallback);
}
