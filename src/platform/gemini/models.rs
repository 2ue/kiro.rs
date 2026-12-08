use std::collections::HashSet;

use serde::Deserialize;

use crate::common::contracts::models::{ModelCapabilityItem, ModelResolution};
use crate::common::contracts::platform::Platform;
use crate::config::{ModelMappingConfig, ModelResolutionMode};
use crate::platform::{PlatformModelRules, pricing::PricingSource};

/// 内置 Gemini 模型种子的来源标识。种子只提供目录/展示知识：经 `resolve` 的来源过滤后
/// 永远不会成为调度解析目标（见 `models/catalog.rs` 的 `resolve_model_with_mapping_for_platform`）。
pub(crate) const SEED_SOURCE: &str = "gemini-seed";

/// 内置的 Gemini 文本模型目录，按官方模型文档与弃用页整理：只收当前在列、没有弃用也没有下线的
/// 文本生成模型，不收别名，也不收 Live / TTS / 图像 / 视频 / 向量等专用模型。口径与采集日期见
/// `docs/platform-refactor/08-平台维度.md` 的“内置模型表”一节。
///
/// 顺序有用途：账号测试在没有指定模型、账号也没配支持模型时用第一个，所以第一个放免费层也能用的日常档。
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

/// 种子 JSON 解析失败时的静态兜底，模型、顺序、上下限与输入类型都与 `data/gemini-models.seed.json` 一致
/// （有测试比对），只是不带说明文字。
fn static_seed_models() -> Vec<ModelCapabilityItem> {
    [
        ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
        ("gemini-4-neon", "Gemini 4 Neon"),
        ("gemini-4-carbon", "Gemini 4 Carbon"),
        ("gemini-3.8-flash", "Gemini 3.8 Flash"),
        ("gemini-3.6-flash", "Gemini 3.6 Flash"),
        ("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
        ("gemini-3.1-flash-lite", "Gemini 3.1 Flash-Lite"),
        ("gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview"),
        ("gemini-3-flash-preview", "Gemini 3 Flash Preview"),
        ("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite"),
    ]
    .into_iter()
    .map(|(model, display_name)| ModelCapabilityItem {
        platform: Platform::Gemini,
        listed: true,
        model: model.to_string(),
        display_name: display_name.to_string(),
        description: None,
        max_input_tokens: Some(1_048_576),
        max_output_tokens: Some(65_536),
        supports_prompt_caching: Some(true),
        supported_input_types: ["TEXT", "IMAGE", "AUDIO", "VIDEO", "PDF"]
            .map(str::to_string)
            .to_vec(),
        source: Some(SEED_SOURCE.to_string()),
    })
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
