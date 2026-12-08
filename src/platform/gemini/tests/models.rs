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

#[test]
fn seed_catalog_lists_official_gemini_text_models_and_locks_platform_and_source() {
    let seed = GeminiModelRules.seed_models();
    assert!(!seed.is_empty());
    assert!(seed.iter().all(|item| item.platform == Platform::Gemini));
    assert!(
        seed.iter()
            .all(|item| item.source.as_deref() == Some(SEED_SOURCE))
    );
    assert!(seed.iter().all(|item| item.listed));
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
    // 官方已弃用（请求被改道到别的模型）或已下线的不再内置。
    for dropped in [
        "gemini-4-argon",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-2.0-flash",
        "gemini-2.0-flash-lite",
    ] {
        assert!(!ids.contains(dropped), "seed 不应再含 {dropped}");
    }
    // 不混入 Claude 模型，不含别名/版本展开，也不含 Live / TTS / 图像等专用模型
    assert!(seed.iter().all(|item| item.model.starts_with("gemini-")));
    assert!(seed.iter().all(|item| {
        !["live", "tts", "image", "embedding", "transcribe"]
            .iter()
            .any(|kind| item.model.contains(kind))
    }));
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
