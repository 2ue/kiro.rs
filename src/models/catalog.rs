use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::config::{ModelMappingConfig, ModelResolutionMode};
use crate::models::resolution::{
    ModelResolution, ModelResolutionSource, resolve_model_with_catalog_mapping_and_mode,
};
use crate::platform::Platform;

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

impl ModelCapabilitiesSnapshot {
    fn for_platform(platform: Platform) -> Self {
        let registered = crate::platform::registry()
            .iter()
            .find(|adapter| adapter.platform() == platform);
        let models = registered
            .map(|adapter| adapter.model_rules().seed_models())
            .unwrap_or_default()
            .into_iter()
            .map(|mut model| {
                model.platform = platform;
                (model.model.clone(), model)
            })
            .collect();
        Self {
            models,
            source: registered
                .map(|adapter| adapter.model_rules().seed_source())
                .unwrap_or("unavailable")
                .to_string(),
            last_synced_at: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelCapabilitiesCatalog {
    inner: Arc<RwLock<BTreeMap<Platform, ModelCapabilitiesSnapshot>>>,
}

impl Default for ModelCapabilitiesCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelCapabilitiesCatalog {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(BTreeMap::from([(
                Platform::Claude,
                ModelCapabilitiesSnapshot::for_platform(Platform::Claude),
            )]))),
        }
    }

    pub fn load_persisted_status(&self, status: ModelCapabilitiesStatus) {
        if status.models.is_empty() {
            return;
        }
        self.load_persisted_status_for_platform(Platform::Claude, status)
    }

    pub fn load_persisted_status_for_platform(
        &self,
        platform: Platform,
        status: ModelCapabilitiesStatus,
    ) {
        if status.models.iter().any(|item| item.platform != platform) {
            return;
        }
        let models: BTreeMap<String, ModelCapabilityItem> = status
            .models
            .into_iter()
            .filter(|item| item.platform == platform)
            .filter_map(|item| sanitize_capability_item(item, &status.source))
            .map(|item| (item.model.clone(), item))
            .collect();
        self.inner.write().insert(
            platform,
            ModelCapabilitiesSnapshot {
                models,
                source: status.source,
                last_synced_at: status.last_synced_at,
                last_error: status.last_error,
            },
        );
    }

    pub fn status(&self) -> ModelCapabilitiesStatus {
        self.status_for_platform(Platform::Claude)
    }

    pub fn status_for_platform(&self, platform: Platform) -> ModelCapabilitiesStatus {
        if let Some(snapshot) = self.inner.read().get(&platform) {
            return snapshot.status();
        }
        ModelCapabilitiesSnapshot::for_platform(platform).status()
    }

    pub fn max_output_tokens_for(&self, model: &str) -> Option<i32> {
        self.max_output_tokens_for_platform(Platform::Claude, model)
    }

    pub fn max_output_tokens_for_platform(&self, platform: Platform, model: &str) -> Option<i32> {
        let model = normalize_model_id_for_platform(platform, model);
        self.inner
            .read()
            .get(&platform)
            .and_then(|snapshot| snapshot.models.get(&model))
            .and_then(|item| item.max_output_tokens)
            .filter(|tokens| *tokens > 0)
    }

    pub fn supports_prompt_caching_for_platform(
        &self,
        platform: Platform,
        model: &str,
    ) -> Option<bool> {
        let model = normalize_model_id_for_platform(platform, model);
        self.inner
            .read()
            .get(&platform)
            .and_then(|snapshot| snapshot.models.get(&model))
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
        self.resolve_model_with_mapping_for_platform(
            Platform::Claude,
            requested_model,
            mode,
            model_mapping,
        )
    }

    pub fn resolve_model_with_mapping_for_platform(
        &self,
        platform: Platform,
        requested_model: &str,
        mode: ModelResolutionMode,
        model_mapping: &ModelMappingConfig,
    ) -> ModelResolution {
        let snapshots = self.inner.read();
        let empty = ModelCapabilitiesSnapshot::for_platform(platform);
        let inner = snapshots.get(&platform).unwrap_or(&empty);
        let platform_seed_source = crate::platform::registry()
            .iter()
            .find(|adapter| adapter.platform() == platform)
            .map(|adapter| adapter.model_rules().seed_source());
        // The built-in seed is protocol/listing knowledge only. It must never become a
        // scheduler target before a real account catalog has been synchronized; otherwise a
        // request could silently acquire a credential for a model that no account advertised.
        let models = inner
            .models
            .values()
            .filter(|item| item.source.as_deref() != platform_seed_source)
            .map(|item| item.model.clone())
            .collect::<Vec<_>>();
        let manual_models = inner
            .models
            .values()
            .filter(|item| is_manual_source(item.source.as_deref()))
            .map(|item| item.model.clone())
            .collect::<std::collections::HashSet<_>>();
        let mut resolution = if platform == Platform::Claude {
            resolve_model_with_catalog_mapping_and_mode(
                requested_model,
                &models,
                mode,
                model_mapping,
            )
        } else if let Some(adapter) = crate::platform::registered_adapter(platform) {
            adapter
                .model_rules()
                .resolve(requested_model, &models, mode, model_mapping)
        } else {
            let requested = normalize_model_id_for_platform(platform, requested_model);
            if models.contains(&requested) {
                ModelResolution::exact(requested)
            } else if matches!(mode, ModelResolutionMode::ExactOnly) {
                ModelResolution::unsupported(requested)
            } else {
                ModelResolution::pass_through(requested)
            }
        };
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
        Self::seed_status_for_platform(Platform::Claude)
    }

    pub fn seed_status_for_platform(platform: Platform) -> ModelCapabilitiesStatus {
        ModelCapabilitiesSnapshot::for_platform(platform).status()
    }

    /// 把平台当前内置种子里有、已持久化目录里没有的模型补进去；已有的条目（包括改过 listed 的）不动，
    /// 种子里已经去掉的旧条目也不删。目录是空的时候不补：空目录是管理员明确清空的结果。
    /// 返回补进去的模型 id。
    pub fn merge_missing_seed_models_for_platform(
        platform: Platform,
        status: &mut ModelCapabilitiesStatus,
    ) -> Vec<String> {
        if status.models.is_empty() {
            return Vec::new();
        }
        let existing: std::collections::HashSet<String> = status
            .models
            .iter()
            .map(|item| normalize_model_id_for_platform(platform, &item.model))
            .collect();
        let mut added = Vec::new();
        for item in Self::seed_status_for_platform(platform).models {
            if existing.contains(&item.model) {
                continue;
            }
            added.push(item.model.clone());
            status.models.push(item);
        }
        if !added.is_empty() {
            status.model_count = status.models.len();
            status.available = true;
        }
        added
    }

    #[cfg(test)]
    pub fn upsert_manual_model(&self, item: ModelCapabilityItem) -> ModelCapabilitiesStatus {
        self.upsert_manual_model_for_platform(Platform::Claude, item)
    }

    pub fn upsert_manual_model_for_platform(
        &self,
        platform: Platform,
        item: ModelCapabilityItem,
    ) -> ModelCapabilitiesStatus {
        if item.platform != platform {
            return self.status_for_platform(platform);
        }
        self.upsert_item_for_platform(platform, item, MANUAL_SOURCE)
    }

    pub fn upsert_catalog_item_for_platform(
        &self,
        platform: Platform,
        item: ModelCapabilityItem,
    ) -> ModelCapabilitiesStatus {
        if item.platform != platform {
            return self.status_for_platform(platform);
        }
        let source = item
            .source
            .clone()
            .unwrap_or_else(|| SYNCED_SOURCE.to_string());
        self.upsert_item_for_platform(platform, item, &source)
    }

    fn upsert_item_for_platform(
        &self,
        platform: Platform,
        item: ModelCapabilityItem,
        source: &str,
    ) -> ModelCapabilitiesStatus {
        let Some(item) = sanitize_capability_item(item, source) else {
            return self.status_for_platform(platform);
        };
        let mut snapshots = self.inner.write();
        let inner = snapshots
            .entry(platform)
            .or_insert_with(|| ModelCapabilitiesSnapshot::for_platform(platform));
        inner.models.insert(item.model.clone(), item);
        inner.status()
    }

    pub fn delete_manual_model_for_platform(
        &self,
        platform: Platform,
        model: &str,
    ) -> ModelCapabilitiesStatus {
        let model = normalize_model_id_for_platform(platform, model);
        let mut snapshots = self.inner.write();
        let inner = snapshots
            .entry(platform)
            .or_insert_with(|| ModelCapabilitiesSnapshot::for_platform(platform));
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
    item.model = normalize_model_id_for_platform(item.platform, &item.model);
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

pub fn normalize_model_id_for_platform(platform: Platform, model: &str) -> String {
    if platform == Platform::Claude {
        normalize_model_id(model)
    } else {
        let normalized = model.trim().to_ascii_lowercase();
        normalized
            .strip_prefix("models/")
            .unwrap_or(&normalized)
            .to_string()
    }
}

#[cfg(test)]
#[path = "g1_catalog_tests.rs"]
mod g1_catalog_tests;
