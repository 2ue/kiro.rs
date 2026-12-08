use serde::{Deserialize, Serialize};

use crate::common::contracts::models::{ModelCapabilitiesStatus, ModelCapabilityItem};
use crate::platform::claude::types::Model;

fn normalize_model_id(model: &str) -> String {
    crate::common::model_id::normalize_model_id(model).unwrap_or_default()
}

pub const SEED_SOURCE: &str = "anthropic-seed";
const SEED_JSON: &str = include_str!("../../../data/anthropic-models.seed.json");

impl ModelCapabilitiesStatus {
    /// 早期版本持久化的“built-in”目录：启动时换成当前内置模型表。
    pub fn should_refresh_from_seed(&self) -> bool {
        self.source == "built-in"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedModelCapabilities {
    #[allow(dead_code)]
    version: Option<String>,
    #[allow(dead_code)]
    source: Option<String>,
    models: Vec<ModelCapabilityItem>,
}

pub(crate) fn seed_model_capabilities() -> Vec<ModelCapabilityItem> {
    serde_json::from_str::<SeedModelCapabilities>(SEED_JSON)
        .map(|seed| {
            seed.models
                .into_iter()
                .filter(|item| !item.model.trim().is_empty())
                .map(|mut item| {
                    item.model = normalize_model_id(&item.model);
                    if item.display_name.trim().is_empty() {
                        item.display_name = item.model.clone();
                    }
                    if item.supported_input_types.is_empty() {
                        item.supported_input_types = vec!["TEXT".to_string()];
                    }
                    item.source = Some(SEED_SOURCE.to_string());
                    item
                })
                .collect()
        })
        .unwrap_or_else(|err| {
            tracing::warn!(
                "加载内置 Anthropic 模型 seed 失败，使用静态兼容模型继续: {}",
                err
            );
            static_model_capabilities()
        })
}

pub fn strip_model_compat_suffixes(model: &str) -> (String, bool) {
    let value = strip_model_1m_suffix(model);
    if let Some(base) = value.strip_suffix("-thinking") {
        (base.to_string(), true)
    } else {
        (value, false)
    }
}

pub fn strip_model_1m_suffix(model: &str) -> String {
    let value = normalize_model_id(model);
    if let Some(base) = value.strip_suffix("[1m]") {
        return base.to_string();
    }
    if let Some(base) = value.strip_suffix("-thinking") {
        if let Some(base_without_1m) = base.strip_suffix("[1m]") {
            return format!("{}-thinking", base_without_1m);
        }
    }
    value
}

fn model_version_numbers(model: &str) -> Vec<u32> {
    let mut numbers = Vec::new();
    let mut current = String::new();
    for ch in model.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            if let Ok(value) = current.parse::<u32>() {
                numbers.push(value);
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        if let Ok(value) = current.parse::<u32>() {
            numbers.push(value);
        }
    }
    numbers
}

fn static_model_capabilities() -> Vec<ModelCapabilityItem> {
    static_anthropic_models()
        .into_iter()
        .map(|model| ModelCapabilityItem {
            platform: crate::common::contracts::platform::Platform::Claude,
            listed: true,
            model: model.id,
            display_name: model.display_name,
            description: None,
            max_input_tokens: Some(if model.max_tokens >= 128_000 {
                1_000_000
            } else {
                200_000
            }),
            max_output_tokens: Some(model.max_tokens),
            supports_prompt_caching: Some(true),
            supported_input_types: vec!["TEXT".to_string(), "IMAGE".to_string()],
            source: Some(SEED_SOURCE.to_string()),
        })
        .collect()
}

pub fn static_anthropic_models() -> Vec<Model> {
    // 仅作 seed JSON 解析失败时的兜底，与 data/anthropic-models.seed.json 保持同一口径：真实模型，不含别名与 thinking 变体。
    let specs = [
        ("claude-opus-4-8", "Claude Opus 4.8", 1_779_926_400, 128_000),
        ("claude-opus-4-7", "Claude Opus 4.7", 1_776_276_000, 128_000),
        ("claude-opus-4-6", "Claude Opus 4.6", 1_770_163_200, 128_000),
        (
            "claude-sonnet-4-6",
            "Claude Sonnet 4.6",
            1_771_286_400,
            128_000,
        ),
        (
            "claude-opus-4-5-20251101",
            "Claude Opus 4.5",
            1_763_942_400,
            64_000,
        ),
        (
            "claude-sonnet-4-5-20250929",
            "Claude Sonnet 4.5",
            1_759_104_000,
            64_000,
        ),
        (
            "claude-haiku-4-5-20251001",
            "Claude Haiku 4.5",
            1_760_486_400,
            64_000,
        ),
    ];

    specs
        .into_iter()
        .map(|(id, display_name, created, max_tokens)| Model {
            listed: true,
            id: id.to_string(),
            object: "model".to_string(),
            created,
            created_at: crate::platform::claude::types::model_created_at_rfc3339(created),
            owned_by: "anthropic".to_string(),
            display_name: display_name.to_string(),
            model_type: "model".to_string(),
            max_tokens,
            max_input_tokens: None,
            context_window: None,
        })
        .collect()
}

pub(crate) fn model_created_at(model: &str) -> i64 {
    // 稳定即可：同一模型每次 /v1/models 返回相同元数据。带日期后缀的用日期，否则按版本号排序给一个单调时间。
    let normalized = normalize_model_id(model);
    if let Some(date) = normalized
        .rsplit('-')
        .next()
        .filter(|seg| seg.len() == 8 && seg.bytes().all(|b| b.is_ascii_digit()))
    {
        let (y, m, d) = (&date[..4], &date[4..6], &date[6..8]);
        if let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i32>(), m.parse::<u32>(), d.parse::<u32>())
            && let Some(dt) = chrono::NaiveDate::from_ymd_opt(y, m, d)
        {
            return dt
                .and_hms_opt(0, 0, 0)
                .map(|t| t.and_utc().timestamp())
                .unwrap_or(UNKNOWN_MODEL_CREATED_AT);
        }
    }
    let versions = model_version_numbers(&normalized);
    if versions.is_empty() {
        return UNKNOWN_MODEL_CREATED_AT;
    }
    // 4.5 -> 2025-09, 4.6 -> 2026-02, 5.x -> 2026-06 起；只求单调，不求精确。
    let major = versions[0] as i64;
    let minor = versions.get(1).copied().unwrap_or(0) as i64;
    UNKNOWN_MODEL_CREATED_AT + (major * 12 + minor) * 30 * 86_400
}

/// 2025-01-01T00:00:00Z，用于上游目录中没有发布时间的模型。
const UNKNOWN_MODEL_CREATED_AT: i64 = 1_735_689_600;
