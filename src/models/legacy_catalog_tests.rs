//! Claude 内置模型表与模型列表接口条目的测试，以及其它测试共用的取列表辅助方法。
//! 请求模型的放行与映射见 `g1_catalog_tests.rs`。

use crate::models::catalog::*;

impl ModelCapabilitiesCatalog {
    pub fn anthropic_models(&self) -> Vec<crate::platform::claude::types::Model> {
        crate::platform::claude::local::all_models(&self.status().models)
    }

    pub fn standard_anthropic_models(&self) -> Vec<crate::platform::claude::types::Model> {
        crate::platform::adapter(crate::platform::Platform::Claude)
            .local_endpoints()
            .listed_models(&self.status().models)
            .into_iter()
            .map(crate::platform::claude::local::protocol_model)
            .collect()
    }
}

mod tests {
    use super::*;
    use crate::platform::Platform;
    use crate::platform::claude::models::{
        SEED_SOURCE, seed_model_capabilities, static_anthropic_models,
    };

    fn entry(model: &str, listed: bool) -> ModelCapabilityItem {
        ModelCapabilityItem {
            platform: Platform::Claude,
            listed,
            model: model.to_string(),
            display_name: model.to_string(),
            description: None,
            max_input_tokens: Some(200_000),
            max_output_tokens: Some(64_000),
            supports_prompt_caching: Some(true),
            supported_input_types: vec!["TEXT".to_string()],
            source: Some(MANUAL_SOURCE.to_string()),
        }
    }

    #[test]
    fn seed_includes_opus_4_8_as_one_m_context_model() {
        let catalog = ModelCapabilitiesCatalog::new();
        let opus = catalog
            .status()
            .models
            .into_iter()
            .find(|model| model.model == "claude-opus-4-8")
            .expect("seed should include claude-opus-4-8");

        assert_eq!(opus.max_input_tokens, Some(1_000_000));
        assert_eq!(opus.max_output_tokens, Some(128_000));

        let exposed = catalog
            .anthropic_models()
            .into_iter()
            .find(|model| model.id == "claude-opus-4-8")
            .expect("models endpoint should expose claude-opus-4-8");
        assert_eq!(exposed.max_input_tokens, Some(1_000_000));
        assert_eq!(exposed.context_window, Some(1_000_000));
    }

    /// 内置表只收官方的真实模型名：没有短别名，没有 `-thinking` / `[1m]` 写法，没有点号版本。
    /// 这些写法要放行就得管理员自己加进清单或写映射规则。
    #[test]
    fn builtin_table_holds_official_model_ids_only() {
        let seed = seed_model_capabilities();
        assert!(!seed.is_empty());
        let mut seen = std::collections::HashSet::new();
        for item in &seed {
            let id = item.model.as_str();
            assert!(seen.insert(id), "重复的内置模型: {id}");
            assert_eq!(item.source.as_deref(), Some(SEED_SOURCE));
            assert!(id.starts_with("claude-"), "不是完整的模型名: {id}");
            assert_eq!(id, id.trim().to_ascii_lowercase(), "没有规范化: {id}");
            assert!(!id.ends_with("-thinking"), "thinking 写法: {id}");
            assert!(!id.contains('['), "带上下文后缀: {id}");
            assert!(!id.contains('.'), "点号版本: {id}");
            assert!(item.listed, "内置模型默认列出: {id}");
        }
        for official in [
            "claude-fable-5-2",
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-haiku-4-5-20251001",
            "claude-haiku-4-5",
        ] {
            assert!(seen.contains(official), "内置表缺 {official}");
        }
    }

    /// 种子 JSON 解析失败时的静态兜底里，每个模型都必须是内置表里有的。
    #[test]
    fn static_fallback_models_are_all_in_the_builtin_table() {
        let seed = seed_model_capabilities()
            .into_iter()
            .map(|item| item.model)
            .collect::<std::collections::HashSet<_>>();
        for model in static_anthropic_models() {
            assert!(seed.contains(&model.id), "{} 不在内置表里", model.id);
        }
    }

    /// 清单里开了“列出”的条目原样列出：不按名字形态过滤，也不把几种写法合并成一条。
    #[test]
    fn listing_returns_exactly_the_listed_entries() {
        let catalog = ModelCapabilitiesCatalog::new();
        catalog.replace_models_for_platform(
            Platform::Claude,
            vec![
                entry("claude-opus-5", true),
                entry("claude-opus-5-thinking", true),
                entry("claude-opus-5[1m]", true),
                entry("claude-sonnet-4.5", true),
                entry("opus", true),
                entry("provider/custom@2026", true),
                entry("claude-haiku-4-5", true),
                entry("claude-haiku-4-5-20251001", true),
                entry("claude-sonnet-5", false),
            ],
        );
        let listed = catalog
            .standard_anthropic_models()
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>();
        assert_eq!(
            listed,
            vec![
                "claude-haiku-4-5",
                "claude-haiku-4-5-20251001",
                "claude-opus-5",
                "claude-opus-5-thinking",
                "claude-opus-5[1m]",
                "claude-sonnet-4.5",
                "opus",
                "provider/custom@2026",
            ]
        );
        // 不区分是否列出的全量视图里有关掉“列出”的条目。
        assert!(
            catalog
                .anthropic_models()
                .iter()
                .any(|model| model.id == "claude-sonnet-5" && !model.listed)
        );
    }

    #[test]
    fn hidden_entries_are_not_listed() {
        let catalog = ModelCapabilitiesCatalog::new();
        let mut status = ModelCapabilitiesCatalog::seed_status();
        for item in &mut status.models {
            if item.model.contains("sonnet") {
                item.listed = false;
            }
        }
        catalog.load_persisted_status(status);
        let models = catalog.standard_anthropic_models();
        assert!(!models.is_empty());
        assert!(models.iter().all(|model| !model.id.contains("sonnet")));
        assert!(models.iter().any(|model| model.id.contains("opus")));
    }

    #[test]
    fn default_listing_is_the_builtin_table() {
        let listed = ModelCapabilitiesCatalog::default()
            .standard_anthropic_models()
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>();
        let mut builtin = seed_model_capabilities()
            .into_iter()
            .map(|item| item.model)
            .collect::<Vec<_>>();
        builtin.sort();
        assert_eq!(listed, builtin);
    }
}
