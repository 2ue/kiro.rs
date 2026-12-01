use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::config::{ModelMappingConfig, ModelResolutionMode};
use crate::models::resolution::{
    ModelResolution, ModelResolutionSource, resolve_model_with_catalog_mapping_and_mode,
};
use crate::platform::{Platform, adapter};

fn seed_model_capabilities() -> Vec<ModelCapabilityItem> {
    adapter(Platform::Claude).model_rules().seed_models()
}

fn seed_source() -> &'static str {
    adapter(Platform::Claude).model_rules().seed_source()
}

pub const MANUAL_SOURCE: &str = "manual";
/// 从公信力来源同步并经用户确认加入的模型。
pub const SYNCED_SOURCE: &str = "synced";

pub use crate::common::contracts::models::ModelCapabilityItem;

pub use crate::common::contracts::models::ModelCapabilitiesStatus;

#[derive(Debug, Clone)]
struct ModelCapabilitiesSnapshot {
    models: BTreeMap<String, ModelCapabilityItem>,
    source: String,
    last_synced_at: Option<String>,
    last_error: Option<String>,
}

impl ModelCapabilitiesSnapshot {
    fn status(&self) -> ModelCapabilitiesStatus {
        let models: Vec<ModelCapabilityItem> = self.models.values().cloned().collect();
        ModelCapabilitiesStatus {
            available: !models.is_empty(),
            source: self.source.clone(),
            model_count: models.len(),
            last_synced_at: self.last_synced_at.clone(),
            last_error: self.last_error.clone(),
            models,
        }
    }
}

impl Default for ModelCapabilitiesSnapshot {
    fn default() -> Self {
        let models = seed_model_capabilities()
            .into_iter()
            .map(|model| (model.model.clone(), model))
            .collect::<BTreeMap<_, _>>();
        Self {
            models,
            source: seed_source().to_string(),
            last_synced_at: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelCapabilitiesCatalog {
    inner: Arc<RwLock<ModelCapabilitiesSnapshot>>,
}

impl Default for ModelCapabilitiesCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelCapabilitiesCatalog {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(ModelCapabilitiesSnapshot::default())),
        }
    }

    pub fn load_persisted_status(&self, status: ModelCapabilitiesStatus) {
        if status.models.is_empty() {
            return;
        }
        let models: BTreeMap<String, ModelCapabilityItem> = status
            .models
            .into_iter()
            .filter_map(|item| sanitize_capability_item(item, &status.source))
            .map(|item| (item.model.clone(), item))
            .collect();
        if models.is_empty() {
            return;
        }
        let mut inner = self.inner.write();
        inner.models = models;
        inner.source = status.source;
        inner.last_synced_at = status.last_synced_at;
        inner.last_error = status.last_error;
    }

    pub fn status(&self) -> ModelCapabilitiesStatus {
        self.inner.read().status()
    }

    pub fn max_output_tokens_for(&self, model: &str) -> Option<i32> {
        let model = normalize_model_id(model);
        self.inner
            .read()
            .models
            .get(&model)
            .and_then(|item| item.max_output_tokens)
            .filter(|tokens| *tokens > 0)
    }

    pub fn supports_prompt_caching_for(&self, model: &str) -> Option<bool> {
        let model = normalize_model_id(model);
        self.inner
            .read()
            .models
            .get(&model)
            .and_then(|item| item.supports_prompt_caching)
    }

    #[cfg(test)]
    pub fn resolve_model(&self, requested_model: &str) -> ModelResolution {
        self.resolve_model_with_mode(requested_model, ModelResolutionMode::Compatible)
    }

    #[cfg(test)]
    pub fn resolve_model_with_mode(
        &self,
        requested_model: &str,
        mode: ModelResolutionMode,
    ) -> ModelResolution {
        self.resolve_model_with_mapping(requested_model, mode, &ModelMappingConfig::default())
    }

    pub fn resolve_model_with_mapping(
        &self,
        requested_model: &str,
        mode: ModelResolutionMode,
        model_mapping: &ModelMappingConfig,
    ) -> ModelResolution {
        let inner = self.inner.read();
        // The built-in seed is protocol/listing knowledge only. It must never become a
        // scheduler target before a real account catalog has been synchronized; otherwise a
        // request could silently acquire a credential for a model that no account advertised.
        let models = inner
            .models
            .values()
            .filter(|item| item.source.as_deref() != Some(seed_source()))
            .map(|item| item.model.clone())
            .collect::<Vec<_>>();
        let manual_models = inner
            .models
            .values()
            .filter(|item| is_manual_source(item.source.as_deref()))
            .map(|item| item.model.clone())
            .collect::<std::collections::HashSet<_>>();
        let mut resolution = resolve_model_with_catalog_mapping_and_mode(
            requested_model,
            &models,
            mode,
            model_mapping,
        );
        if let Some(upstream_model) = resolution.upstream_model.as_deref() {
            if manual_models.contains(upstream_model) {
                resolution.source = ModelResolutionSource::Manual;
                if let Some(note) = resolution.note.take() {
                    resolution.note = Some(format!("{} (manual supplement)", note));
                } else {
                    resolution.note = Some("manual supplement".to_string());
                }
            }
        }
        resolution
    }

    pub fn seed_status() -> ModelCapabilitiesStatus {
        let models = seed_model_capabilities();
        ModelCapabilitiesStatus {
            available: !models.is_empty(),
            source: seed_source().to_string(),
            model_count: models.len(),
            last_synced_at: None,
            last_error: None,
            models,
        }
    }

    pub fn upsert_manual_model(&self, item: ModelCapabilityItem) -> ModelCapabilitiesStatus {
        let Some(item) = sanitize_capability_item(item, MANUAL_SOURCE) else {
            return self.status();
        };
        let mut inner = self.inner.write();
        inner.models.insert(item.model.clone(), item);
        inner.status()
    }

    /// 写入一条带明确来源的目录项（同步确认加入用）。
    pub fn upsert_catalog_item(&self, item: ModelCapabilityItem) -> ModelCapabilitiesStatus {
        let source = item
            .source
            .clone()
            .unwrap_or_else(|| SYNCED_SOURCE.to_string());
        let Some(item) = sanitize_capability_item(item, &source) else {
            return self.status();
        };
        let mut inner = self.inner.write();
        inner.models.insert(item.model.clone(), item);
        inner.status()
    }

    pub fn delete_manual_model(&self, model: &str) -> ModelCapabilitiesStatus {
        let model = normalize_model_id(model);
        let mut inner = self.inner.write();
        if inner
            .models
            .get(&model)
            .is_some_and(|item| is_manual_source(item.source.as_deref()))
        {
            inner.models.remove(&model);
        }
        inner.status()
    }
}

fn sanitize_capability_item(
    mut item: ModelCapabilityItem,
    default_source: &str,
) -> Option<ModelCapabilityItem> {
    item.model = normalize_model_id(&item.model);
    if item.model.is_empty() {
        return None;
    }
    item.display_name = item.display_name.trim().to_string();
    if item.display_name.is_empty() {
        item.display_name = item.model.clone();
    }
    item.description = item
        .description
        .and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string()));
    item.max_input_tokens = item.max_input_tokens.filter(|value| *value > 0);
    item.max_output_tokens = item.max_output_tokens.filter(|value| *value > 0);
    item.supported_input_types = normalize_supported_input_types(item.supported_input_types);
    item.source = Some(
        item.source
            .as_deref()
            .filter(|source| !source.trim().is_empty())
            .unwrap_or(default_source)
            .trim()
            .to_string(),
    );
    Some(item)
}

pub fn normalize_supported_input_types(values: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for value in values {
        let value = value.trim().to_ascii_uppercase();
        if value.is_empty() || normalized.contains(&value) {
            continue;
        }
        normalized.push(value);
    }
    if normalized.is_empty() {
        normalized.push("TEXT".to_string());
    }
    normalized
}

pub fn is_manual_source(source: Option<&str>) -> bool {
    source.is_some_and(|source| source.eq_ignore_ascii_case(MANUAL_SOURCE))
}

pub fn normalize_model_id(model: &str) -> String {
    crate::models::id::normalize_model_id(model).unwrap_or_default()
}
