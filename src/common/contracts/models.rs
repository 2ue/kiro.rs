use serde::{Deserialize, Serialize};

use super::platform::Platform;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ModelListQuery {
    pub(crate) limit: Option<usize>,
    pub(crate) after_id: Option<String>,
    pub(crate) before_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CatalogModel {
    pub listed: bool,
    pub id: String,
    pub created: i64,
    pub display_name: String,
    pub max_tokens: i32,
    pub max_input_tokens: Option<i32>,
    pub context_window: Option<i32>,
}

fn default_listed() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilityItem {
    #[serde(default)]
    pub platform: Platform,
    #[serde(default = "default_listed")]
    pub listed: bool,
    pub model: String,
    pub display_name: String,
    pub description: Option<String>,
    pub max_input_tokens: Option<i32>,
    pub max_output_tokens: Option<i32>,
    pub supports_prompt_caching: Option<bool>,
    pub supported_input_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// 请求模型经过平台清单和全局显式映射后的结论。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelResolutionSource {
    /// 在平台清单里，没有命中全局映射，按原名继续。
    Listed,
    /// 命中了一条全局显式映射规则。
    Mapping,
    /// 平台清单为空：不限制模型，按原名继续。
    PassThrough,
    /// 平台清单不为空，请求模型不在其中。
    Unsupported,
}

impl ModelResolutionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Listed => "listed",
            Self::Mapping => "mapping",
            Self::PassThrough => "pass_through",
            Self::Unsupported => "unsupported",
        }
    }
}

/// 随调度请求携带的解析结论。只在命中全局映射（`upstream_model` 为映射目标）或被清单拒绝时有值；
/// 按原名继续的请求三个字段都是 `None`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelResolutionOutcome {
    pub upstream_model: Option<String>,
    pub source: Option<String>,
    pub note: Option<String>,
}

impl ModelResolutionOutcome {
    /// 请求模型不在平台清单里，调度前就该拒绝。
    pub fn is_unsupported(&self) -> bool {
        self.source.as_deref() == Some(ModelResolutionSource::Unsupported.as_str())
    }
}

impl From<&ModelResolution> for ModelResolutionOutcome {
    fn from(resolution: &ModelResolution) -> Self {
        match resolution.source {
            ModelResolutionSource::Listed | ModelResolutionSource::PassThrough => Self::default(),
            ModelResolutionSource::Mapping => Self {
                upstream_model: resolution.upstream_model.clone(),
                source: Some(resolution.source.as_str().to_string()),
                note: resolution.note.clone(),
            },
            ModelResolutionSource::Unsupported => Self {
                upstream_model: None,
                source: Some(resolution.source.as_str().to_string()),
                note: resolution.note.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelResolution {
    pub requested_model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_model: Option<String>,
    pub source: ModelResolutionSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ModelResolution {
    pub fn listed(model: String) -> Self {
        Self {
            requested_model: model.clone(),
            upstream_model: Some(model),
            source: ModelResolutionSource::Listed,
            note: None,
        }
    }

    /// `upstream_model` 是规则里写的目标名，保留大小写，映射后原样往下传。
    pub fn mapped(requested_model: String, upstream_model: String) -> Self {
        let note = Some(format!("{} -> {}", requested_model, upstream_model));
        Self {
            requested_model,
            upstream_model: Some(upstream_model),
            source: ModelResolutionSource::Mapping,
            note,
        }
    }

    pub fn unsupported(requested_model: String) -> Self {
        Self {
            requested_model,
            upstream_model: None,
            source: ModelResolutionSource::Unsupported,
            note: Some("model is not in the platform model list".to_string()),
        }
    }

    pub fn pass_through(requested_model: String) -> Self {
        Self {
            requested_model: requested_model.clone(),
            upstream_model: Some(requested_model),
            source: ModelResolutionSource::PassThrough,
            note: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelMappingMode {
    Passthrough,
    PassthroughMapping,
    DirectMapping,
    ProcessedMapping,
}

impl Default for ModelMappingMode {
    fn default() -> Self {
        Self::PassthroughMapping
    }
}

impl ModelMappingMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "passthrough" | "pass_through" => Some(Self::Passthrough),
            "passthrough_mapping" | "pass_through_mapping" | "passthrough_with_mapping" => {
                Some(Self::PassthroughMapping)
            }
            "direct_mapping" | "direct" => Some(Self::DirectMapping),
            "processed_mapping" | "processed" => Some(Self::ProcessedMapping),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::PassthroughMapping => "passthrough_mapping",
            Self::DirectMapping => "direct_mapping",
            Self::ProcessedMapping => "processed_mapping",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilitiesStatus {
    pub available: bool,
    pub source: String,
    pub model_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub models: Vec<ModelCapabilityItem>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ModelFilterMode {
    #[default]
    Allowlist,
    Denylist,
}
