use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use super::pricing::ModelPricing;
use crate::common::contracts::platform::Platform;
use crate::common::contracts::usage::CacheUsage;

pub use crate::platform::pricing::PricingSource;

pub use crate::common::contracts::pricing::RemoteModelCandidate;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPriceItem {
    #[serde(default)]
    pub platform: Platform,
    pub model: String,
    pub pricing: ModelPricing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingStatus {
    pub available: bool,
    pub source: String,
    pub source_url: String,
    pub model_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub models: Vec<ModelPriceItem>,
}

#[derive(Debug, Clone)]
struct PricingSnapshot {
    prices: HashMap<String, ModelPricing>,
    sources: HashMap<String, String>,
    source: String,
    source_url: String,
    last_synced_at: Option<String>,
    last_error: Option<String>,
}

impl PricingSnapshot {
    fn status(&self, platform: Platform) -> PricingStatus {
        let mut models: Vec<ModelPriceItem> = self
            .prices
            .iter()
            .map(|(model, pricing)| ModelPriceItem {
                platform,
                model: model.clone(),
                pricing: *pricing,
                source: self.sources.get(model).cloned(),
            })
            .collect();
        models.sort_by(|a, b| a.model.cmp(&b.model));

        PricingStatus {
            available: !self.prices.is_empty(),
            source: self.source.clone(),
            source_url: self.source_url.clone(),
            model_count: self.prices.len(),
            last_synced_at: self.last_synced_at.clone(),
            last_error: self.last_error.clone(),
            models,
        }
    }
}

impl PricingSnapshot {
    fn with_source(platform: Platform, source: &dyn PricingSource) -> Self {
        let prices = source
            .fallback_prices()
            .into_iter()
            .map(|(model, price)| {
                (
                    model,
                    if platform == Platform::Claude {
                        price
                    } else {
                        price.for_platform(platform)
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let sources = prices
            .keys()
            .map(|model| (model.clone(), source.fallback_source().to_string()))
            .collect();
        Self {
            prices,
            sources,
            source: source.fallback_source().to_string(),
            source_url: source.source_url().to_string(),
            last_synced_at: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PricingCatalog {
    sources: Arc<RwLock<HashMap<Platform, &'static dyn PricingSource>>>,
    inner: Arc<RwLock<HashMap<Platform, PricingSnapshot>>>,
    /// 只在拉取远端价格时才需要。构建 reqwest Client 会加载系统根证书（rustls 下在 macOS
    /// 要读钥匙串，单次约百毫秒且互斥），所以延迟到首次使用，克隆之间共享同一个实例。
    client: Arc<OnceLock<reqwest::Client>>,
}

impl Default for PricingCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl PricingCatalog {
    pub fn new() -> Self {
        Self::with_source(
            crate::platform::adapter(crate::platform::Platform::Claude)
                .model_rules()
                .pricing_source(),
        )
    }

    pub fn with_source(source: &'static dyn PricingSource) -> Self {
        Self {
            sources: Arc::new(RwLock::new(HashMap::from([(Platform::Claude, source)]))),
            inner: Arc::new(RwLock::new(HashMap::from([(
                Platform::Claude,
                PricingSnapshot::with_source(Platform::Claude, source),
            )]))),
            client: Arc::new(OnceLock::new()),
        }
    }

    pub fn register_source_for_platform(
        &self,
        platform: Platform,
        source: &'static dyn PricingSource,
    ) {
        self.sources.write().insert(platform, source);
        self.inner
            .write()
            .entry(platform)
            .or_insert_with(|| PricingSnapshot::with_source(platform, source));
    }

    fn source_for_platform(&self, platform: Platform) -> Option<&'static dyn PricingSource> {
        self.sources.read().get(&platform).copied().or_else(|| {
            crate::platform::registry()
                .iter()
                .find(|adapter| adapter.platform() == platform)
                .map(|adapter| adapter.model_rules().pricing_source())
        })
    }

    pub fn load_persisted_status(&self, status: PricingStatus) {
        if status.models.is_empty() {
            return;
        }
        self.load_persisted_status_for_platform(Platform::Claude, status)
    }

    pub fn load_persisted_status_for_platform(&self, platform: Platform, status: PricingStatus) {
        if status.models.iter().any(|item| item.platform != platform) {
            return;
        }
        let mut prices = HashMap::with_capacity(status.models.len());
        let mut sources = HashMap::with_capacity(status.models.len());
        for item in status
            .models
            .into_iter()
            .filter(|item| item.platform == platform)
        {
            let model = normalize_pricing_model_id_for_platform(platform, &item.model);
            if model.is_empty() || item.pricing.validate().is_err() {
                continue;
            }
            prices.insert(
                model.clone(),
                if platform == Platform::Claude {
                    item.pricing
                } else {
                    item.pricing.for_platform(platform)
                },
            );
            sources.insert(model, item.source.unwrap_or_else(|| status.source.clone()));
        }
        self.inner.write().insert(
            platform,
            PricingSnapshot {
                prices,
                sources,
                source: status.source,
                source_url: status.source_url,
                last_synced_at: status.last_synced_at,
                last_error: status.last_error,
            },
        );
    }

    pub fn status(&self) -> PricingStatus {
        self.status_for_platform(Platform::Claude)
    }

    pub fn status_for_platform(&self, platform: Platform) -> PricingStatus {
        if let Some(snapshot) = self.inner.read().get(&platform) {
            return snapshot.status(platform);
        }
        self.empty_snapshot_for_platform(platform).status(platform)
    }

    fn empty_snapshot_for_platform(&self, platform: Platform) -> PricingSnapshot {
        self.source_for_platform(platform)
            .map(|source| PricingSnapshot::with_source(platform, source))
            .unwrap_or_else(|| PricingSnapshot {
                prices: HashMap::new(),
                sources: HashMap::new(),
                source: "unavailable".to_string(),
                source_url: String::new(),
                last_synced_at: None,
                last_error: None,
            })
    }

    pub fn model_pricing(&self, model: &str) -> Option<ModelPricing> {
        self.model_pricing_for_platform(Platform::Claude, model)
    }

    fn pricing_candidates_for_platform(&self, platform: Platform, model: &str) -> Vec<String> {
        self.source_for_platform(platform)
            .map(|source| source.model_candidates(model))
            .unwrap_or_else(|| vec![normalize_pricing_model_id_for_platform(platform, model)])
    }

    fn find_pricing_for_platform(
        &self,
        platform: Platform,
        model: &str,
    ) -> Option<(String, ModelPricing)> {
        let candidates = self.pricing_candidates_for_platform(platform, model);
        let inner = self.inner.read();
        let configured = inner.get(&platform).and_then(|snapshot| {
            candidates.iter().find_map(|candidate| {
                snapshot
                    .prices
                    .get(candidate)
                    .copied()
                    .filter(|price| price.is_usable())
                    .map(|price| (candidate.clone(), price))
            })
        });
        drop(inner);
        configured.or_else(|| {
            let prices = self.source_for_platform(platform)?.fallback_prices();
            candidates.iter().find_map(|candidate| {
                prices
                    .get(candidate)
                    .copied()
                    .filter(|price| price.is_usable())
                    .map(|price| {
                        (
                            candidate.clone(),
                            if platform == Platform::Claude {
                                price
                            } else {
                                price.for_platform(platform)
                            },
                        )
                    })
            })
        })
    }

    pub fn model_pricing_for_platform(
        &self,
        platform: Platform,
        model: &str,
    ) -> Option<ModelPricing> {
        self.find_pricing_for_platform(platform, model)
            .map(|(_, price)| price)
    }

    pub fn effective_model_pricing_for_platform(
        &self,
        platform: Platform,
        model: &str,
        usage: CacheUsage,
    ) -> Option<ModelPricing> {
        self.model_pricing_for_platform(platform, model)
            .map(|price| price.effective_for_usage(usage))
    }

    pub fn estimate(&self, model: &str, usage: CacheUsage) -> PricingEstimate {
        self.estimate_for_platform(Platform::Claude, model, usage)
    }

    pub fn estimate_for_platform(
        &self,
        platform: Platform,
        model: &str,
        usage: CacheUsage,
    ) -> PricingEstimate {
        if let Some((model, pricing)) = self.find_pricing_for_platform(platform, model) {
            PricingEstimate {
                model,
                available: true,
                cost_usd: pricing.estimate_for_platform(platform, usage),
            }
        } else {
            let model = self
                .pricing_candidates_for_platform(platform, model)
                .last()
                .cloned()
                .unwrap_or_else(|| normalize_pricing_model_id_for_platform(platform, model));
            PricingEstimate {
                model,
                available: false,
                cost_usd: 0.0,
            }
        }
    }

    pub fn upsert_manual_price(&self, model: &str, pricing: ModelPricing) -> Option<PricingStatus> {
        self.upsert_manual_price_for_platform(Platform::Claude, model, pricing)
    }

    pub fn upsert_manual_price_for_platform(
        &self,
        platform: Platform,
        model: &str,
        pricing: ModelPricing,
    ) -> Option<PricingStatus> {
        if !pricing.is_usable() || pricing.validate().is_err() {
            return None;
        }
        let model = normalize_pricing_model_id_for_platform(platform, model);
        if model.is_empty() {
            return None;
        }
        let source = self
            .source_for_platform(platform)
            .map(|source| source.manual_source())
            .unwrap_or("manual");
        let empty = self.empty_snapshot_for_platform(platform);
        let mut snapshots = self.inner.write();
        let inner = snapshots.entry(platform).or_insert(empty);
        inner.prices.insert(
            model.clone(),
            if platform == Platform::Claude {
                pricing
            } else {
                pricing.for_platform(platform)
            },
        );
        inner.sources.insert(model, source.to_string());
        Some(inner.status(platform))
    }

    pub fn delete_manual_price(&self, model: &str) -> PricingStatus {
        self.delete_manual_price_for_platform(Platform::Claude, model)
    }

    pub fn delete_manual_price_for_platform(
        &self,
        platform: Platform,
        model: &str,
    ) -> PricingStatus {
        let model = normalize_pricing_model_id_for_platform(platform, model);
        let source = self
            .source_for_platform(platform)
            .map(|source| source.manual_source())
            .unwrap_or("manual");
        let empty = self.empty_snapshot_for_platform(platform);
        let mut snapshots = self.inner.write();
        let inner = snapshots.entry(platform).or_insert(empty);
        if inner
            .sources
            .get(&model)
            .is_some_and(|value| value.eq_ignore_ascii_case(source))
        {
            inner.prices.remove(&model);
            inner.sources.remove(&model);
        }
        inner.status(platform)
    }

    pub async fn sync_for_models(
        &self,
        candidate_models: impl IntoIterator<Item = String>,
    ) -> PricingStatus {
        self.sync_for_models_for_platform(Platform::Claude, candidate_models)
            .await
    }

    pub async fn sync_for_models_for_platform(
        &self,
        platform: Platform,
        candidate_models: impl IntoIterator<Item = String>,
    ) -> PricingStatus {
        let Some(source) = self.source_for_platform(platform) else {
            let empty = self.empty_snapshot_for_platform(platform);
            let mut snapshots = self.inner.write();
            let inner = snapshots.entry(platform).or_insert(empty);
            inner.last_error = Some("平台价格来源尚未注册".to_string());
            return inner.status(platform);
        };
        let candidate_models = source.sync_candidates(candidate_models.into_iter().collect());
        match self.fetch_remote_prices(source, &candidate_models).await {
            Ok(prices) => {
                let empty = self.empty_snapshot_for_platform(platform);
                let mut snapshots = self.inner.write();
                let inner = snapshots.entry(platform).or_insert(empty);
                let remote_models = prices.keys().cloned().collect::<BTreeSet<_>>();
                let mut merged: HashMap<_, _> = prices
                    .into_iter()
                    .map(|(model, price)| {
                        (
                            model,
                            if platform == Platform::Claude {
                                price
                            } else {
                                price.for_platform(platform)
                            },
                        )
                    })
                    .collect();
                for (model, pricing) in inner
                    .prices
                    .iter()
                    .filter(|(model, _)| {
                        inner.sources.get(*model).is_some_and(|item_source| {
                            item_source.eq_ignore_ascii_case(source.manual_source())
                        })
                    })
                    .map(|(model, pricing)| (model.clone(), *pricing))
                    .collect::<Vec<_>>()
                {
                    merged.entry(model).or_insert(pricing);
                }
                let sources = merged
                    .keys()
                    .map(|model| {
                        let source = if inner.sources.get(model).is_some_and(|item_source| {
                            item_source.eq_ignore_ascii_case(source.manual_source())
                        }) && !remote_models.contains(model)
                        {
                            source.manual_source()
                        } else {
                            source.remote_source()
                        };
                        (model.clone(), source.to_string())
                    })
                    .collect();
                inner.prices = merged;
                inner.sources = sources;
                inner.source = source.remote_source().to_string();
                inner.source_url = source.source_url().to_string();
                inner.last_synced_at = Some(Utc::now().to_rfc3339());
                inner.last_error = None;
                inner.status(platform)
            }
            Err(err) => {
                tracing::warn!("同步模型价格失败，不影响请求调度: {}", err);
                let empty = self.empty_snapshot_for_platform(platform);
                let mut snapshots = self.inner.write();
                let inner = snapshots.entry(platform).or_insert(empty);
                inner.last_error = Some(err.to_string());
                inner.status(platform)
            }
        }
    }

    async fn fetch_remote_prices(
        &self,
        source: &dyn PricingSource,
        candidate_models: &BTreeSet<String>,
    ) -> anyhow::Result<HashMap<String, ModelPricing>> {
        let value: serde_json::Value = self
            .client
            .get_or_init(reqwest::Client::new)
            .get(source.source_url())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        source.parse_prices(&value, candidate_models)
    }
}

impl PricingCatalog {
    pub async fn fetch_remote_model_candidates(&self) -> anyhow::Result<Vec<RemoteModelCandidate>> {
        self.fetch_remote_model_candidates_for_platform(Platform::Claude)
            .await
    }

    pub async fn fetch_remote_model_candidates_for_platform(
        &self,
        platform: Platform,
    ) -> anyhow::Result<Vec<RemoteModelCandidate>> {
        let source = self
            .source_for_platform(platform)
            .ok_or_else(|| anyhow::anyhow!("平台价格来源尚未注册"))?;
        let value: serde_json::Value = self
            .client
            .get_or_init(reqwest::Client::new)
            .get(source.source_url())
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(source.parse_model_candidates(&value))
    }
}

#[derive(Debug, Clone)]
pub struct PricingEstimate {
    pub model: String,
    pub available: bool,
    pub cost_usd: f64,
}

pub fn normalize_pricing_model_id(model: &str) -> String {
    crate::models::id::normalize_model_id(model).unwrap_or_default()
}

pub fn normalize_pricing_model_id_for_platform(platform: Platform, model: &str) -> String {
    crate::models::catalog::normalize_model_id_for_platform(platform, model)
}

#[cfg(test)]
#[path = "g1_catalog_tests.rs"]
mod g1_catalog_tests;
