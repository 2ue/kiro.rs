use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use super::pricing::ModelPricing;
use crate::common::contracts::usage::CacheUsage;

pub use crate::platform::pricing::PricingSource;

pub use crate::common::contracts::pricing::RemoteModelCandidate;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPriceItem {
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
    fn status(&self) -> PricingStatus {
        let mut models: Vec<ModelPriceItem> = self
            .prices
            .iter()
            .map(|(model, pricing)| ModelPriceItem {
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
    fn with_source(source: &dyn PricingSource) -> Self {
        let prices = source.fallback_prices();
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
    source: &'static dyn PricingSource,
    inner: Arc<RwLock<PricingSnapshot>>,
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
            source,
            inner: Arc::new(RwLock::new(PricingSnapshot::with_source(source))),
            client: Arc::new(OnceLock::new()),
        }
    }

    pub fn load_persisted_status(&self, status: PricingStatus) {
        if status.models.is_empty() {
            return;
        }
        let mut prices = HashMap::with_capacity(status.models.len());
        let mut sources = HashMap::with_capacity(status.models.len());
        for item in status.models {
            let model = normalize_pricing_model_id(&item.model);
            prices.insert(model.clone(), item.pricing);
            sources.insert(model, item.source.unwrap_or_else(|| status.source.clone()));
        }
        let mut inner = self.inner.write();
        inner.prices = prices;
        inner.sources = sources;
        inner.source = status.source;
        inner.source_url = status.source_url;
        inner.last_synced_at = status.last_synced_at;
        inner.last_error = status.last_error;
    }

    pub fn status(&self) -> PricingStatus {
        self.inner.read().status()
    }

    /// 按与 `estimate` 相同的候选顺序返回模型单价；找不到可用价格时返回 None。
    pub fn model_pricing(&self, model: &str) -> Option<ModelPricing> {
        let pricing_candidates = self.source.model_candidates(model);
        let inner = self.inner.read();
        let configured = pricing_candidates.iter().find_map(|candidate| {
            inner
                .prices
                .get(candidate)
                .copied()
                .filter(|pricing| pricing.is_usable())
        });
        drop(inner);
        configured.or_else(|| {
            let builtin_prices = self.source.fallback_prices();
            pricing_candidates.iter().find_map(|candidate| {
                builtin_prices
                    .get(candidate)
                    .copied()
                    .filter(|pricing| pricing.is_usable())
            })
        })
    }

    pub fn estimate(&self, model: &str, usage: CacheUsage) -> PricingEstimate {
        let pricing_candidates = self.source.model_candidates(model);
        let fallback_model = pricing_candidates
            .last()
            .cloned()
            .unwrap_or_else(|| self.source.canonical_model(model));
        let inner = self.inner.read();
        let pricing = pricing_candidates.iter().find_map(|candidate| {
            inner
                .prices
                .get(candidate)
                .copied()
                .filter(|pricing| pricing.is_usable())
                .map(|pricing| (candidate.clone(), pricing))
        });
        drop(inner);

        match pricing {
            Some((model, pricing)) => PricingEstimate {
                model,
                available: true,
                cost_usd: pricing.estimate(usage),
            },
            None => {
                let builtin_prices = self.source.fallback_prices();
                if let Some((model, pricing)) = pricing_candidates.iter().find_map(|candidate| {
                    builtin_prices
                        .get(candidate)
                        .copied()
                        .filter(|pricing| pricing.is_usable())
                        .map(|pricing| (candidate.clone(), pricing))
                }) {
                    PricingEstimate {
                        model,
                        available: true,
                        cost_usd: pricing.estimate(usage),
                    }
                } else {
                    PricingEstimate {
                        model: fallback_model,
                        available: false,
                        cost_usd: 0.0,
                    }
                }
            }
        }
    }

    pub fn upsert_manual_price(&self, model: &str, pricing: ModelPricing) -> Option<PricingStatus> {
        if !pricing.is_usable() {
            return None;
        }
        let model = normalize_pricing_model_id(model);
        if model.is_empty() {
            return None;
        }
        let mut inner = self.inner.write();
        inner.prices.insert(model.clone(), pricing);
        inner
            .sources
            .insert(model, self.source.manual_source().to_string());
        Some(inner.status())
    }

    pub fn delete_manual_price(&self, model: &str) -> PricingStatus {
        let model = normalize_pricing_model_id(model);
        let mut inner = self.inner.write();
        if inner
            .sources
            .get(&model)
            .is_some_and(|source| source.eq_ignore_ascii_case(self.source.manual_source()))
        {
            inner.prices.remove(&model);
            inner.sources.remove(&model);
        }
        inner.status()
    }

    pub async fn sync_for_models(
        &self,
        candidate_models: impl IntoIterator<Item = String>,
    ) -> PricingStatus {
        let candidate_models = self
            .source
            .sync_candidates(candidate_models.into_iter().collect());
        match self.fetch_remote_prices(&candidate_models).await {
            Ok(prices) => {
                let mut inner = self.inner.write();
                let remote_models = prices.keys().cloned().collect::<BTreeSet<_>>();
                let mut merged = prices;
                for (model, pricing) in inner
                    .prices
                    .iter()
                    .filter(|(model, _)| {
                        inner.sources.get(*model).is_some_and(|source| {
                            source.eq_ignore_ascii_case(self.source.manual_source())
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
                        let source = if inner.sources.get(model).is_some_and(|source| {
                            source.eq_ignore_ascii_case(self.source.manual_source())
                        }) && !remote_models.contains(model)
                        {
                            self.source.manual_source()
                        } else {
                            self.source.remote_source()
                        };
                        (model.clone(), source.to_string())
                    })
                    .collect();
                inner.prices = merged;
                inner.sources = sources;
                inner.source = self.source.remote_source().to_string();
                inner.source_url = self.source.source_url().to_string();
                inner.last_synced_at = Some(Utc::now().to_rfc3339());
                inner.last_error = None;
                inner.status()
            }
            Err(err) => {
                tracing::warn!("同步模型价格失败，不影响请求调度: {}", err);
                let mut inner = self.inner.write();
                inner.last_error = Some(err.to_string());
                inner.status()
            }
        }
    }

    async fn fetch_remote_prices(
        &self,
        candidate_models: &BTreeSet<String>,
    ) -> anyhow::Result<HashMap<String, ModelPricing>> {
        let value: serde_json::Value = self
            .client
            .get_or_init(reqwest::Client::new)
            .get(self.source.source_url())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        self.source.parse_prices(&value, candidate_models)
    }
}

impl PricingCatalog {
    pub async fn fetch_remote_model_candidates(&self) -> anyhow::Result<Vec<RemoteModelCandidate>> {
        let value: serde_json::Value = self
            .client
            .get_or_init(reqwest::Client::new)
            .get(self.source.source_url())
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(self.source.parse_model_candidates(&value))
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
