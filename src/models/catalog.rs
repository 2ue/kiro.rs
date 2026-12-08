use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::config::ModelMappingConfig;
use crate::models::resolution::ModelResolution;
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

/// 各平台的模型清单。
///
/// 清单同时是放行名单：某平台的清单不为空时，只放行清单里的模型（按请求里的原名精确比对，
/// 与条目是否在模型列表接口里列出无关）；清单为空时该平台不限制模型。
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
    /// 每个已注册平台都从内置模型表起步。
    pub fn new() -> Self {
        let mut snapshots = BTreeMap::from([(
            Platform::Claude,
            ModelCapabilitiesSnapshot::for_platform(Platform::Claude),
        )]);
        for adapter in crate::platform::registry() {
            let platform = adapter.platform();
            snapshots
                .entry(platform)
                .or_insert_with(|| ModelCapabilitiesSnapshot::for_platform(platform));
        }
        Self {
            inner: Arc::new(RwLock::new(snapshots)),
        }
    }

    /// 各平台清单都为空、不限制模型的目录。给与模型放行无关的测试用。
    #[cfg(test)]
    pub fn unrestricted() -> Self {
        let catalog = Self::new();
        for platform in Platform::ALL {
            catalog.replace_models_for_platform(platform, Vec::new());
        }
        catalog
    }

    #[cfg(test)]
    pub fn load_persisted_status(&self, status: ModelCapabilitiesStatus) {
        self.load_persisted_status_for_platform(Platform::Claude, status)
    }

    /// 用持久化的清单整体替换该平台的内存清单。空清单照样生效：那是管理员清空后的状态。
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

    #[cfg(test)]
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

    /// 该平台清单为空，即不限制模型。
    #[cfg(test)]
    pub fn admits_any_model(&self, platform: Platform) -> bool {
        self.inner
            .read()
            .get(&platform)
            .is_none_or(|snapshot| snapshot.models.is_empty())
    }

    /// 请求模型先过平台清单，再过全局显式映射。
    ///
    /// - 清单不为空且请求模型不在清单里：`Unsupported`，调用方应直接拒绝。比对用请求里的原名
    ///   （只忽略大小写和首尾空格），不做带日期/不带日期、`-thinking`、`[1m]`、短别名等任何转换。
    /// - 命中一条启用的全局规则：`Mapping`，`upstream_model` 是规则目标。目标不需要在清单里。
    /// - 其余按原名继续：清单不为空是 `Listed`，清单为空是 `PassThrough`。
    pub fn resolve_model_for_platform(
        &self,
        platform: Platform,
        requested_model: &str,
        model_mapping: &ModelMappingConfig,
    ) -> ModelResolution {
        let requested = normalize_model_id_for_platform(platform, requested_model);
        if requested.is_empty() {
            return ModelResolution::unsupported(requested);
        }
        let unrestricted = {
            let snapshots = self.inner.read();
            match snapshots.get(&platform) {
                Some(snapshot) if snapshot.models.is_empty() => true,
                Some(snapshot) if snapshot.models.contains_key(&requested) => false,
                Some(_) => return ModelResolution::unsupported(requested),
                None => true,
            }
        };
        if let Some(target) = model_mapping.target_for(&requested) {
            return ModelResolution::mapped(requested, target.to_string());
        }
        if unrestricted {
            ModelResolution::pass_through(requested)
        } else {
            ModelResolution::listed(requested)
        }
    }

    #[cfg(test)]
    pub fn seed_status() -> ModelCapabilitiesStatus {
        Self::seed_status_for_platform(Platform::Claude)
    }

    /// 平台的内置模型表。
    pub fn seed_status_for_platform(platform: Platform) -> ModelCapabilitiesStatus {
        ModelCapabilitiesSnapshot::for_platform(platform).status()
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

    /// 从清单里删掉给定模型，不区分来源（内置的也能删）。返回实际删掉的模型 id。
    pub fn remove_models_for_platform(&self, platform: Platform, models: &[String]) -> Vec<String> {
        let mut snapshots = self.inner.write();
        let inner = snapshots
            .entry(platform)
            .or_insert_with(|| ModelCapabilitiesSnapshot::for_platform(platform));
        let mut removed = Vec::new();
        for model in models {
            let model = normalize_model_id_for_platform(platform, model);
            if inner.models.remove(&model).is_some() {
                removed.push(model);
            }
        }
        removed
    }

    /// 把清单整体换成给定条目；传空即清空（之后该平台不限制模型）。
    pub fn replace_models_for_platform(
        &self,
        platform: Platform,
        items: Vec<ModelCapabilityItem>,
    ) -> ModelCapabilitiesStatus {
        let mut snapshots = self.inner.write();
        let inner = snapshots
            .entry(platform)
            .or_insert_with(|| ModelCapabilitiesSnapshot::for_platform(platform));
        let default_source = inner.source.clone();
        inner.models = items
            .into_iter()
            .filter(|item| item.platform == platform)
            .filter_map(|item| sanitize_capability_item(item, &default_source))
            .map(|item| (item.model.clone(), item))
            .collect();
        inner.status()
    }
}

/// 平台的内置模型表，按表里的顺序（较新的模型在前）。
pub fn builtin_models_for_platform(platform: Platform) -> Vec<ModelCapabilityItem> {
    crate::platform::registered_adapter(platform)
        .map(|adapter| adapter.model_rules().seed_models())
        .unwrap_or_default()
        .into_iter()
        .map(|mut model| {
            model.platform = platform;
            model
        })
        .collect()
}

/// 平台内置模型表里的一条；`model` 可以是任意大小写。
pub fn builtin_model_for_platform(platform: Platform, model: &str) -> Option<ModelCapabilityItem> {
    let model = normalize_model_id_for_platform(platform, model);
    builtin_models_for_platform(platform)
        .into_iter()
        .find(|item| item.model == model)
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

/// 模型名的比对形式：去首尾空格、转小写；Gemini 另去掉资源名前缀 `models/`。
/// 除此之外不做任何改写，清单、账号名单、路由规则、映射来源都用它比对。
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
