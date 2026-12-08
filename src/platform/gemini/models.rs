use serde::Deserialize;

use crate::common::contracts::models::ModelCapabilityItem;
use crate::common::contracts::platform::Platform;
use crate::platform::{PlatformModelRules, pricing::PricingSource};

/// 内置 Gemini 模型表条目的来源标识。
pub(crate) const SEED_SOURCE: &str = "gemini-seed";

/// 内置的 Gemini 模型目录，按官方模型文档与弃用页整理，都是走 `generateContent` 的模型：
/// 当前在列的文本生成模型；官方已弃用、但接口没有下线、请求会被自动转到新模型的旧文本模型 ID
/// （默认不对外列出）；图像生成模型。不收别名、已下线的模型，也不收 Live / TTS / 视频 / 音乐 /
/// 向量 / 智能体等走别的协议的专用模型。口径与采集日期见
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

const ALL_INPUTS: &[&str] = &["TEXT", "IMAGE", "AUDIO", "VIDEO", "PDF"];

fn static_item(
    model: &str,
    display_name: &str,
    (max_input, max_output): (i32, i32),
    caching: bool,
    inputs: &[&str],
    listed: bool,
) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform: Platform::Gemini,
        listed,
        model: model.to_string(),
        display_name: display_name.to_string(),
        description: None,
        max_input_tokens: Some(max_input),
        max_output_tokens: Some(max_output),
        supports_prompt_caching: Some(caching),
        supported_input_types: inputs.iter().map(|kind| kind.to_string()).collect(),
        source: Some(SEED_SOURCE.to_string()),
    }
}

/// 在列的文本模型：1M 上下文、64K 输出、支持缓存、五种输入，默认对外列出。
fn static_text(model: &str, display_name: &str) -> ModelCapabilityItem {
    static_item(
        model,
        display_name,
        (1_048_576, 65_536),
        true,
        ALL_INPUTS,
        true,
    )
}

/// 官方已弃用、请求会被自动转到新模型的旧文本模型 ID：上下限同上，默认不对外列出。
fn static_legacy(model: &str, display_name: &str, inputs: &[&str]) -> ModelCapabilityItem {
    static_item(
        model,
        display_name,
        (1_048_576, 65_536),
        true,
        inputs,
        false,
    )
}

/// 图像生成模型：不支持缓存，默认对外列出。
fn static_image(
    model: &str,
    display_name: &str,
    limits: (i32, i32),
    inputs: &[&str],
) -> ModelCapabilityItem {
    static_item(model, display_name, limits, false, inputs, true)
}

/// 种子 JSON 解析失败时的静态兜底，模型、顺序、上下限、缓存、输入类型和默认“列出”都与
/// `data/gemini-models.seed.json` 一致（有测试比对），只是不带说明文字。
fn static_seed_models() -> Vec<ModelCapabilityItem> {
    const NO_PDF: &[&str] = &["TEXT", "IMAGE", "AUDIO", "VIDEO"];
    const VISUAL: &[&str] = &["TEXT", "IMAGE", "VIDEO"];
    const VISUAL_PDF: &[&str] = &["TEXT", "IMAGE", "VIDEO", "PDF"];
    const STILL: &[&str] = &["TEXT", "IMAGE"];
    vec![
        static_text("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
        static_text("gemini-4-neon", "Gemini 4 Neon"),
        static_text("gemini-4-carbon", "Gemini 4 Carbon"),
        static_text("gemini-3.8-flash", "Gemini 3.8 Flash"),
        static_text("gemini-3.6-flash", "Gemini 3.6 Flash"),
        static_text("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
        static_text("gemini-3.1-flash-lite", "Gemini 3.1 Flash-Lite"),
        static_text("gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview"),
        static_text("gemini-3-flash-preview", "Gemini 3 Flash Preview"),
        static_text("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite"),
        static_legacy("gemini-4-argon", "Gemini 4 Argon", ALL_INPUTS),
        static_legacy("gemini-3.7-flash", "Gemini 3.7 Flash", ALL_INPUTS),
        static_legacy("gemini-3.5-flash", "Gemini 3.5 Flash", ALL_INPUTS),
        static_legacy("gemini-2.5-pro", "Gemini 2.5 Pro", ALL_INPUTS),
        static_legacy("gemini-2.5-flash", "Gemini 2.5 Flash", NO_PDF),
        static_image(
            "gemini-nano-banana-3",
            "Nano Banana 3",
            (131_072, 65_536),
            VISUAL,
        ),
        static_image(
            "gemini-nano-banana-2.1",
            "Nano Banana 2.1",
            (131_072, 32_768),
            VISUAL_PDF,
        ),
        static_image(
            "gemini-3.1-flash-image",
            "Nano Banana 2",
            (131_072, 32_768),
            VISUAL_PDF,
        ),
        static_image(
            "gemini-3.1-flash-lite-image",
            "Nano Banana 2 Lite",
            (65_536, 4_096),
            VISUAL_PDF,
        ),
        static_image(
            "gemini-3-pro-image",
            "Nano Banana Pro",
            (65_536, 32_768),
            STILL,
        ),
        static_image(
            "gemini-2.5-flash-image",
            "Nano Banana",
            (65_536, 32_768),
            STILL,
        ),
    ]
}

impl PlatformModelRules for GeminiModelRules {
    fn seed_source(&self) -> &'static str {
        SEED_SOURCE
    }
    fn seed_models(&self) -> Vec<ModelCapabilityItem> {
        seed_catalog()
    }
    fn pricing_source(&self) -> &'static dyn PricingSource {
        &super::pricing_source::GEMINI_PRICING_SOURCE
    }
}

#[cfg(test)]
#[path = "tests/models.rs"]
mod tests;
