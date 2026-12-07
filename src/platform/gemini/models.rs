use std::collections::HashSet;

use serde::Deserialize;

use crate::common::contracts::models::{ModelCapabilityItem, ModelResolution};
use crate::common::contracts::platform::Platform;
use crate::config::{ModelMappingConfig, ModelResolutionMode};
use crate::platform::{PlatformModelRules, pricing::PricingSource};

/// 内置 Gemini 模型种子的来源标识。种子只提供目录/展示知识：经 `resolve` 的来源过滤后
/// 永远不会成为调度解析目标（见 `models/catalog.rs` 的 `resolve_model_with_mapping_for_platform`）。
pub(crate) const SEED_SOURCE: &str = "gemini-seed";

/// 从官方公开文档整理的最小文本模型目录。真实 live `GET /v1beta/models` 核验仍需真实 key；
/// 采集来源与边界见 `docs/platform-refactor/history/w2-gemini-official-seed-20261207/README.md`。
const SEED_JSON: &str = include_str!("../../../data/gemini-models.seed.json");

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiModelRules;
pub(crate) static GEMINI_MODEL_RULES: GeminiModelRules = GeminiModelRules;

pub(crate) fn normalize(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    model.strip_prefix("models/").unwrap_or(&model).to_string()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedCatalog {
    #[allow(dead_code)]
    version: Option<String>,
    #[allow(dead_code)]
    source: Option<String>,
    models: Vec<ModelCapabilityItem>,
}

/// 解析内置种子：过滤空 id、归一模型 id、补显示名/输入类型、锁定平台与来源。
/// 解析失败时回退到与种子 JSON 同口径的静态兜底，保证账号测试与目录展示不致空缺。
fn seed_catalog() -> Vec<ModelCapabilityItem> {
    serde_json::from_str::<SeedCatalog>(SEED_JSON)
        .map(|catalog| {
            catalog
                .models
                .into_iter()
                .filter(|item| !item.model.trim().is_empty())
                .map(normalize_seed_item)
                .collect()
        })
        .unwrap_or_else(|err| {
            tracing::warn!("加载内置 Gemini 模型 seed 失败，使用静态兜底继续: {}", err);
            static_seed_models()
        })
}

fn normalize_seed_item(mut item: ModelCapabilityItem) -> ModelCapabilityItem {
    item.platform = Platform::Gemini;
    item.model = normalize(&item.model);
    if item.display_name.trim().is_empty() {
        item.display_name = item.model.clone();
    }
    if item.supported_input_types.is_empty() {
        item.supported_input_types = vec!["TEXT".to_string()];
    }
    item.source = Some(SEED_SOURCE.to_string());
    item
}

/// 种子 JSON 解析失败时的静态兜底，与 `data/gemini-models.seed.json` 保持同一口径：
/// 仅真实官方文本模型，不含别名或非生成类模型。
fn static_seed_models() -> Vec<ModelCapabilityItem> {
    [
        ("gemini-2.5-pro", "Gemini 2.5 Pro", 1_048_576, 65_536),
        ("gemini-2.5-flash", "Gemini 2.5 Flash", 1_048_576, 65_536),
        (
            "gemini-2.5-flash-lite",
            "Gemini 2.5 Flash-Lite",
            1_048_576,
            65_536,
        ),
        ("gemini-2.0-flash", "Gemini 2.0 Flash", 1_048_576, 8_192),
        (
            "gemini-2.0-flash-lite",
            "Gemini 2.0 Flash-Lite",
            1_048_576,
            8_192,
        ),
    ]
    .into_iter()
    .map(
        |(model, display_name, max_input, max_output)| ModelCapabilityItem {
            platform: Platform::Gemini,
            listed: true,
            model: model.to_string(),
            display_name: display_name.to_string(),
            description: None,
            max_input_tokens: Some(max_input),
            max_output_tokens: Some(max_output),
            supports_prompt_caching: Some(true),
            supported_input_types: vec![
                "TEXT".to_string(),
                "IMAGE".to_string(),
                "AUDIO".to_string(),
                "VIDEO".to_string(),
            ],
            source: Some(SEED_SOURCE.to_string()),
        },
    )
    .collect()
}

impl PlatformModelRules for GeminiModelRules {
    fn seed_source(&self) -> &'static str {
        SEED_SOURCE
    }
    fn seed_models(&self) -> Vec<ModelCapabilityItem> {
        seed_catalog()
    }
    fn resolve(
        &self,
        requested: &str,
        available: &[String],
        mode: ModelResolutionMode,
        _mapping: &ModelMappingConfig,
    ) -> ModelResolution {
        let requested = normalize(requested);
        if requested.is_empty() {
            return ModelResolution::unsupported(requested);
        }
        let available: HashSet<_> = available.iter().map(|model| normalize(model)).collect();
        if available.contains(&requested) {
            ModelResolution::exact(requested)
        } else if mode == ModelResolutionMode::ExactOnly {
            ModelResolution::unsupported(requested)
        } else {
            ModelResolution::pass_through(requested)
        }
    }
    fn support_variants(&self, model: &str) -> Vec<String> {
        self.allowlist_variants(model)
    }
    fn allowlist_variants(&self, model: &str) -> Vec<String> {
        self.normalize_routing_model_id(model).into_iter().collect()
    }
    fn support_list_variants(&self, model: &str) -> Vec<String> {
        self.allowlist_variants(model)
    }
    fn normalize_routing_model_id(&self, model: &str) -> Option<String> {
        let value = normalize(model);
        (!value.is_empty()).then_some(value)
    }
    fn base_model(&self, model: &str) -> String {
        normalize(model)
    }
    fn pricing_source(&self) -> &'static dyn PricingSource {
        &super::pricing_source::GEMINI_PRICING_SOURCE
    }
}

#[cfg(test)]
#[path = "tests/models.rs"]
mod tests;
