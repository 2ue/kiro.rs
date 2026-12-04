use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use super::cache::CacheUsage;
pub const DEFAULT_PRICING_SOURCE_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

pub const FALLBACK_SOURCE: &str = "built-in";
pub const LITELLM_SOURCE: &str = "litellm";
pub const MANUAL_PRICING_SOURCE: &str = "manual";

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelPricing {
    pub input_cost_per_token: f64,
    pub output_cost_per_token: f64,
    /// 5-minute cache write (the standard `cache_creation_input_tokens` rate).
    pub cache_creation_input_token_cost: f64,
    /// 1-hour cache write. 0 means "not set": derived as 2x input (Anthropic's 1h write rate).
    #[serde(default)]
    pub cache_creation_1h_input_token_cost: f64,
    pub cache_read_input_token_cost: f64,
}

/// Anthropic prices a 1-hour cache write at 2x the base input rate (5-minute writes: 1.25x).
const ONE_HOUR_CACHE_WRITE_INPUT_MULTIPLIER: f64 = 2.0;

impl ModelPricing {
    pub fn estimate(self, usage: CacheUsage) -> f64 {
        let creation = usage.cache_creation_input_tokens.max(0);
        let creation_1h = usage.cache_creation_1h_input_tokens.max(0).min(creation);
        (usage.input_tokens.max(0) as f64 * self.input_cost_per_token)
            + (usage.output_tokens.max(0) as f64 * self.output_cost_per_token)
            + ((creation - creation_1h) as f64 * self.cache_creation_input_token_cost)
            + (creation_1h as f64 * self.effective_cache_creation_1h_input_token_cost())
            + (usage.cache_read_input_tokens.max(0) as f64 * self.cache_read_input_token_cost)
    }

    /// The 1-hour cache write rate, falling back to 2x input when the source did not set it.
    pub fn effective_cache_creation_1h_input_token_cost(self) -> f64 {
        if self.cache_creation_1h_input_token_cost > 0.0 {
            self.cache_creation_1h_input_token_cost
        } else {
            self.input_cost_per_token * ONE_HOUR_CACHE_WRITE_INPUT_MULTIPLIER
        }
    }

    /// Fills the 1-hour write rate when it is missing, so stored and displayed prices show it.
    pub fn with_derived_cache_creation_1h_cost(mut self) -> Self {
        self.cache_creation_1h_input_token_cost =
            self.effective_cache_creation_1h_input_token_cost();
        self
    }

    fn is_usable(self) -> bool {
        self.input_cost_per_token > 0.0 || self.output_cost_per_token > 0.0
    }
}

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

impl Default for PricingSnapshot {
    fn default() -> Self {
        let prices = fallback_prices();
        let sources = prices
            .keys()
            .map(|model| (model.clone(), FALLBACK_SOURCE.to_string()))
            .collect();
        Self {
            prices,
            sources,
            source: FALLBACK_SOURCE.to_string(),
            source_url: DEFAULT_PRICING_SOURCE_URL.to_string(),
            last_synced_at: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PricingCatalog {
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
        Self {
            inner: Arc::new(RwLock::new(PricingSnapshot::default())),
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
        let pricing_candidates = pricing_model_candidates(model);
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
            let builtin_prices = fallback_prices();
            pricing_candidates.iter().find_map(|candidate| {
                builtin_prices
                    .get(candidate)
                    .copied()
                    .filter(|pricing| pricing.is_usable())
            })
        })
    }

    pub fn estimate(&self, model: &str, usage: CacheUsage) -> PricingEstimate {
        let pricing_candidates = pricing_model_candidates(model);
        let fallback_model = pricing_candidates
            .last()
            .cloned()
            .unwrap_or_else(|| canonical_pricing_model(model));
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
                let builtin_prices = fallback_prices();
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
            .insert(model, MANUAL_PRICING_SOURCE.to_string());
        Some(inner.status())
    }

    pub fn delete_manual_price(&self, model: &str) -> PricingStatus {
        let model = normalize_pricing_model_id(model);
        let mut inner = self.inner.write();
        if inner
            .sources
            .get(&model)
            .is_some_and(|source| source.eq_ignore_ascii_case(MANUAL_PRICING_SOURCE))
        {
            inner.prices.remove(&model);
            inner.sources.remove(&model);
        }
        inner.status()
    }

    pub async fn sync(&self) -> PricingStatus {
        self.apply_remote_prices(self.fetch_remote_prices().await)
    }

    fn apply_remote_prices(
        &self,
        result: anyhow::Result<HashMap<String, ModelPricing>>,
    ) -> PricingStatus {
        match result {
            Ok(prices) => {
                let mut inner = self.inner.write();
                let mut merged = prices;
                let mut sources = merged
                    .keys()
                    .map(|model| (model.clone(), LITELLM_SOURCE.to_string()))
                    .collect::<HashMap<_, _>>();
                for (model, pricing) in inner.prices.iter().filter(|(model, _)| {
                    inner
                        .sources
                        .get(*model)
                        .is_some_and(|source| source.eq_ignore_ascii_case(MANUAL_PRICING_SOURCE))
                }) {
                    merged.insert(model.clone(), *pricing);
                    sources.insert(model.clone(), MANUAL_PRICING_SOURCE.to_string());
                }
                inner.prices = merged;
                inner.sources = sources;
                inner.source = LITELLM_SOURCE.to_string();
                inner.source_url = DEFAULT_PRICING_SOURCE_URL.to_string();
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

    async fn fetch_remote_prices(&self) -> anyhow::Result<HashMap<String, ModelPricing>> {
        let value: serde_json::Value = self
            .client
            .get_or_init(reqwest::Client::new)
            .get(DEFAULT_PRICING_SOURCE_URL)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        parse_litellm_prices(&value)
    }
}

/// 从公信力来源（litellm 的 model_prices_and_context_window.json）解析 Anthropic 直供的 Claude 模型。
/// 只收 `litellm_provider == "anthropic"` 且 `mode == "chat"` 的条目，排除云厂商转售、`-latest` 别名与带日期后缀的重复项以外的所有变体。
#[derive(Debug, Clone)]
pub struct RemoteModelCandidate {
    pub model: String,
    pub max_input_tokens: Option<i32>,
    pub max_output_tokens: Option<i32>,
    pub supports_prompt_caching: Option<bool>,
    pub supports_vision: bool,
    pub has_pricing: bool,
}

pub fn remote_model_source_url() -> &'static str {
    DEFAULT_PRICING_SOURCE_URL
}

pub fn parse_remote_model_candidates(value: &serde_json::Value) -> Vec<RemoteModelCandidate> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, entry) in object {
        let key_lower = key.to_ascii_lowercase();
        if !key_lower.starts_with("claude-")
            || key_lower.contains('/')
            || key_lower.ends_with("-latest")
        {
            continue;
        }
        let provider = entry
            .get("litellm_provider")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mode = entry.get("mode").and_then(|v| v.as_str()).unwrap_or("");
        if provider != "anthropic" || mode != "chat" {
            continue;
        }
        let as_i32 = |k: &str| {
            entry
                .get(k)
                .and_then(|v| v.as_i64())
                .filter(|v| *v > 0)
                .map(|v| v as i32)
        };
        let as_bool = |k: &str| entry.get(k).and_then(|v| v.as_bool());
        out.push(RemoteModelCandidate {
            model: key_lower.replace('.', "-"),
            max_input_tokens: as_i32("max_input_tokens"),
            max_output_tokens: as_i32("max_output_tokens"),
            supports_prompt_caching: as_bool("supports_prompt_caching"),
            supports_vision: as_bool("supports_vision").unwrap_or(false),
            has_pricing: entry
                .get("input_cost_per_token")
                .and_then(|v| v.as_f64())
                .is_some(),
        });
    }
    out.sort_by(|a, b| a.model.cmp(&b.model));
    out.dedup_by(|a, b| a.model == b.model);
    out
}

impl PricingCatalog {
    pub async fn fetch_remote_model_candidates(&self) -> anyhow::Result<Vec<RemoteModelCandidate>> {
        let value: serde_json::Value = self
            .client
            .get_or_init(reqwest::Client::new)
            .get(DEFAULT_PRICING_SOURCE_URL)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(parse_remote_model_candidates(&value))
    }
}

#[derive(Debug, Clone)]
pub struct PricingEstimate {
    pub model: String,
    pub available: bool,
    pub cost_usd: f64,
}

pub fn normalize_pricing_model_id(model: &str) -> String {
    model.trim().to_ascii_lowercase()
}

pub fn canonical_pricing_model(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    let model = model.strip_suffix("[1m]").unwrap_or(&model);
    let model = model.strip_suffix("-thinking").unwrap_or(model);
    let mut parts = model.split('-').collect::<Vec<_>>();
    // Dated Claude ids are request aliases for their versioned pricing entry.
    // Remove any trailing YYYYMMDD segment generically; no model/date allowlist
    // should be needed as upstream catalogs add or retire dated ids.
    if parts
        .last()
        .is_some_and(|value| value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit()))
    {
        parts.pop();
    }
    parts.join("-").replace('.', "-")
}

fn parse_litellm_prices(
    value: &serde_json::Value,
) -> anyhow::Result<HashMap<String, ModelPricing>> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("pricing payload is not an object"))?;
    let mut prices = HashMap::new();
    for (model, entry) in object {
        if entry
            .get("mode")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|mode| !matches!(mode, "chat" | "responses" | "completion"))
        {
            continue;
        }
        let model = normalize_pricing_model_id(model);
        if model.is_empty() {
            continue;
        }
        if let Some(pricing) = pricing_from_entry(entry, &model) {
            prices.insert(model, pricing);
        }
    }

    if prices.is_empty() {
        anyhow::bail!("pricing payload did not contain usable text model prices");
    }

    // Only direct Claude IDs share canonical aliases. Provider/region prices stay exact.
    let aliases = prices
        .iter()
        .filter_map(|(model, pricing)| {
            model.strip_prefix("claude-")?;
            Some((canonical_pricing_model(model), model.clone(), *pricing))
        })
        .collect::<Vec<_>>();
    let mut aliases = aliases;
    aliases.sort_by(|a, b| b.1.cmp(&a.1));
    for (alias, _, pricing) in aliases {
        prices.entry(alias).or_insert(pricing);
    }
    Ok(prices)
}

fn pricing_model_candidates(model: &str) -> Vec<String> {
    let normalized = normalize_pricing_model_id(model);
    if normalized.is_empty() {
        return Vec::new();
    }
    if !normalized.starts_with("claude-") {
        return vec![normalized];
    }

    let mut candidates = Vec::new();
    push_candidate(&mut candidates, &normalized);
    let without_1m = normalized.strip_suffix("[1m]").unwrap_or(&normalized);
    push_candidate(&mut candidates, without_1m);

    if let Some(without_thinking) = without_1m.strip_suffix("-thinking") {
        push_candidate(&mut candidates, without_thinking);
    }

    let normalized_dashes = without_1m.replace('.', "-");
    push_candidate(&mut candidates, &normalized_dashes);
    if let Some(without_thinking) = normalized_dashes.strip_suffix("-thinking") {
        push_candidate(&mut candidates, without_thinking);
    }

    let canonical = canonical_pricing_model(&normalized);
    push_candidate(&mut candidates, &canonical);
    if let Some(family_version) = claude_family_version_candidate(&normalized) {
        push_candidate(&mut candidates, &family_version);
    }
    if let Some(family_version) = claude_family_version_candidate(&canonical) {
        push_candidate(&mut candidates, &family_version);
    }

    candidates
}

fn push_candidate(candidates: &mut Vec<String>, candidate: &str) {
    let candidate = normalize_pricing_model_id(candidate);
    push_candidate_exact(candidates, &candidate);

    let dashed = candidate.replace('.', "-");
    push_candidate_exact(candidates, &dashed);

    if let Some(dotted) = claude_family_minor_dot_candidate(&dashed) {
        push_candidate_exact(candidates, &dotted);
    }
}

fn push_candidate_exact(candidates: &mut Vec<String>, candidate: &str) {
    if !candidate.is_empty() && !candidates.iter().any(|item| item == candidate) {
        candidates.push(candidate.to_string());
    }
}

fn claude_family_minor_dot_candidate(model: &str) -> Option<String> {
    let normalized = normalize_pricing_model_id(model);
    let start = normalized.find("claude-")?;
    let prefix = &normalized[..start];
    let rest = &normalized[start + "claude-".len()..];
    let family = ["opus", "sonnet", "haiku"]
        .into_iter()
        .find(|family| rest.starts_with(&format!("{}-", family)))?;
    let version = &rest[family.len() + 1..];
    let (major, after_major) = take_leading_digits(version)?;
    let after_major = after_major.strip_prefix(['-', '.'])?;
    let (minor, tail) = take_leading_digits(after_major)?;
    if major.is_empty() || minor.is_empty() {
        return None;
    }
    Some(format!(
        "{}claude-{}-{}.{}{}",
        prefix, family, major, minor, tail
    ))
}

fn take_leading_digits(value: &str) -> Option<(&str, &str)> {
    let len = value
        .char_indices()
        .take_while(|(_, ch)| ch.is_ascii_digit())
        .last()
        .map(|(idx, ch)| idx + ch.len_utf8())
        .unwrap_or(0);
    (len > 0).then(|| value.split_at(len))
}

fn claude_family_version_candidate(model: &str) -> Option<String> {
    let normalized = normalize_pricing_model_id(model).replace('.', "-");
    let start = normalized.find("claude-")?;
    let rest = &normalized[start + "claude-".len()..];
    let family = ["opus", "sonnet", "haiku"]
        .into_iter()
        .find(|family| rest.starts_with(&format!("{}-", family)))?;
    let version = &rest[family.len() + 1..];
    let mut numbers = Vec::new();
    let mut current = String::new();
    for ch in version.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            if let Ok(value) = current.parse::<u32>() {
                numbers.push(value);
            }
            current.clear();
            if numbers.len() >= 2 {
                break;
            }
        }
    }
    if numbers.len() < 2 && !current.is_empty() {
        if let Ok(value) = current.parse::<u32>() {
            numbers.push(value);
        }
    }
    if numbers.len() >= 2 {
        Some(format!("claude-{}-{}-{}", family, numbers[0], numbers[1]))
    } else {
        None
    }
}

fn pricing_from_entry(value: &serde_json::Value, model: &str) -> Option<ModelPricing> {
    let input = number_field(value, "input_cost_per_token")?;
    let claude = model.contains("claude-");
    let pricing = ModelPricing {
        input_cost_per_token: input,
        output_cost_per_token: number_field(value, "output_cost_per_token")?,
        cache_creation_input_token_cost: number_field(value, "cache_creation_input_token_cost")
            .unwrap_or(input * if claude { 1.25 } else { 1.0 }),
        cache_creation_1h_input_token_cost: number_field(
            value,
            "cache_creation_input_token_cost_above_1hr",
        )
        .unwrap_or(input * if claude { 2.0 } else { 1.0 }),
        cache_read_input_token_cost: number_field(value, "cache_read_input_token_cost")
            .unwrap_or(input * if claude { 0.1 } else { 1.0 }),
    }
    .with_derived_cache_creation_1h_cost();
    pricing.is_usable().then_some(pricing)
}

fn number_field(value: &serde_json::Value, field: &str) -> Option<f64> {
    value
        .get(field)
        .and_then(serde_json::Value::as_f64)
        .filter(|price| price.is_finite() && *price >= 0.0)
}

fn fallback_prices() -> HashMap<String, ModelPricing> {
    BTreeMap::from([
        (
            "claude-haiku-4-5",
            ModelPricing {
                input_cost_per_token: 0.000001,
                output_cost_per_token: 0.000005,
                cache_creation_input_token_cost: 0.00000125,
                cache_creation_1h_input_token_cost: 0.000002,
                cache_read_input_token_cost: 0.0000001,
            },
        ),
        (
            "claude-sonnet-4-5",
            ModelPricing {
                input_cost_per_token: 0.000003,
                output_cost_per_token: 0.000015,
                cache_creation_input_token_cost: 0.00000375,
                cache_creation_1h_input_token_cost: 0.000006,
                cache_read_input_token_cost: 0.0000003,
            },
        ),
        (
            "claude-sonnet-4-6",
            ModelPricing {
                input_cost_per_token: 0.000003,
                output_cost_per_token: 0.000015,
                cache_creation_input_token_cost: 0.00000375,
                cache_creation_1h_input_token_cost: 0.000006,
                cache_read_input_token_cost: 0.0000003,
            },
        ),
        (
            "claude-opus-4-5",
            ModelPricing {
                input_cost_per_token: 0.000005,
                output_cost_per_token: 0.000025,
                cache_creation_input_token_cost: 0.00000625,
                cache_creation_1h_input_token_cost: 0.00001,
                cache_read_input_token_cost: 0.0000005,
            },
        ),
        (
            "claude-opus-4-6",
            ModelPricing {
                input_cost_per_token: 0.000005,
                output_cost_per_token: 0.000025,
                cache_creation_input_token_cost: 0.00000625,
                cache_creation_1h_input_token_cost: 0.00001,
                cache_read_input_token_cost: 0.0000005,
            },
        ),
        (
            "claude-opus-4-7",
            ModelPricing {
                input_cost_per_token: 0.000005,
                output_cost_per_token: 0.000025,
                cache_creation_input_token_cost: 0.00000625,
                cache_creation_1h_input_token_cost: 0.00001,
                cache_read_input_token_cost: 0.0000005,
            },
        ),
    ])
    .into_iter()
    .map(|(model, pricing)| (model.to_string(), pricing))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_pricing_model_maps_aliases_and_thinking_suffixes() {
        assert_eq!(canonical_pricing_model("opus"), "opus");
        assert_eq!(
            canonical_pricing_model("claude-opus-4-5-20251101-thinking"),
            "claude-opus-4-5"
        );
        assert_eq!(
            canonical_pricing_model("claude-sonnet-4-6[1m]"),
            "claude-sonnet-4-6"
        );
        assert_eq!(
            canonical_pricing_model("claude-sonnet-4-6-thinking[1m]"),
            "claude-sonnet-4-6"
        );
    }

    #[test]
    fn fallback_pricing_estimates_cache_tokens() {
        let catalog = PricingCatalog::new();
        let usage = CacheUsage {
            total_input_tokens: 100_000,
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 3_000,
            cache_read_input_tokens: 96_990,
            cache_creation_5m_input_tokens: 3_000,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-sonnet-4-6", usage);

        assert!(estimate.available);
        assert!(estimate.cost_usd > 0.0);
        assert_eq!(estimate.model, "claude-sonnet-4-6");
    }

    #[test]
    fn persisted_remote_pricing_keeps_builtin_estimate_fallback() {
        let catalog = PricingCatalog::new();
        catalog.load_persisted_status(PricingStatus {
            available: true,
            source: LITELLM_SOURCE.to_string(),
            source_url: DEFAULT_PRICING_SOURCE_URL.to_string(),
            model_count: 1,
            last_synced_at: Some("2026-06-09T00:00:00Z".to_string()),
            last_error: None,
            models: vec![ModelPriceItem {
                model: "claude-sonnet-4-5".to_string(),
                pricing: ModelPricing {
                    input_cost_per_token: 0.000003,
                    output_cost_per_token: 0.000015,
                    cache_creation_input_token_cost: 0.00000375,
                    cache_creation_1h_input_token_cost: 0.0,
                    cache_read_input_token_cost: 0.0000003,
                },
                source: Some(LITELLM_SOURCE.to_string()),
            }],
        });
        let usage = CacheUsage {
            total_input_tokens: 100_000,
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 3_000,
            cache_read_input_tokens: 96_990,
            cache_creation_5m_input_tokens: 3_000,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-sonnet-4-6", usage);

        assert!(estimate.available);
        assert!(estimate.cost_usd > 0.0);
        assert_eq!(estimate.model, "claude-sonnet-4-6");
    }

    #[test]
    fn manual_pricing_estimates_exact_model_before_canonical_alias() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-5-20270101",
            ModelPricing {
                input_cost_per_token: 0.00001,
                output_cost_per_token: 0.00002,
                cache_creation_input_token_cost: 0.0000125,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.000001,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 50,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-5-20270101", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-5-20270101");
        assert!((estimate.cost_usd - 0.002).abs() < f64::EPSILON);
    }

    #[test]
    fn estimate_falls_back_to_same_family_version_price() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-4-8",
            ModelPricing {
                input_cost_per_token: 0.000005,
                output_cost_per_token: 0.000025,
                cache_creation_input_token_cost: 0.00000625,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.0000005,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 100,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-4-8-20260529-thinking", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-4-8");
        assert!((estimate.cost_usd - 0.003).abs() < f64::EPSILON);
    }

    #[test]
    fn estimate_matches_dashed_request_to_dotted_price_model() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-4.8",
            ModelPricing {
                input_cost_per_token: 0.000007,
                output_cost_per_token: 0.000031,
                cache_creation_input_token_cost: 0.000008,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.0000007,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-4-8", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-4.8");
        assert!((estimate.cost_usd - 0.00101).abs() < f64::EPSILON);
    }

    #[test]
    fn estimate_matches_dotted_request_to_dashed_price_model() {
        let catalog = PricingCatalog::new();
        catalog.upsert_manual_price(
            "claude-opus-4-8",
            ModelPricing {
                input_cost_per_token: 0.000007,
                output_cost_per_token: 0.000031,
                cache_creation_input_token_cost: 0.000008,
                cache_creation_1h_input_token_cost: 0.0,
                cache_read_input_token_cost: 0.0000007,
            },
        );
        let usage = CacheUsage {
            total_input_tokens: 100,
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };

        let estimate = catalog.estimate("claude-opus-4.8", usage);

        assert!(estimate.available);
        assert_eq!(estimate.model, "claude-opus-4-8");
        assert!((estimate.cost_usd - 0.00101).abs() < f64::EPSILON);
    }

    #[test]
    fn independent_catalog_prices_new_claude_and_external_models_without_accounts() {
        let value = serde_json::json!({
            "claude-opus-9-1-20290101": {
                "mode": "chat",
                "input_cost_per_token": 0.000005,
                "output_cost_per_token": 0.000025,
                "cache_creation_input_token_cost": 0.00000625,
                "cache_read_input_token_cost": 0.0000005
            },
            "external-v9": {
                "mode": "responses",
                "input_cost_per_token": 0.000002,
                "output_cost_per_token": 0.000008,
                "cache_read_input_token_cost": 0.000001
            }
        });
        let catalog = PricingCatalog::new();
        let status = catalog.apply_remote_prices(parse_litellm_prices(&value));
        assert!(status.last_error.is_none());
        let usage = CacheUsage {
            total_input_tokens: 150,
            input_tokens: 100,
            output_tokens: 10,
            cache_read_input_tokens: 50,
            cache_creation_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let claude = catalog.estimate("claude-opus-9-1-thinking[1m]", usage);
        assert!(claude.available);
        assert!((claude.cost_usd - 0.000775).abs() < 1e-12);
        let external = catalog.estimate("external-v9", usage);
        assert!(external.available);
        assert!((external.cost_usd - 0.00033).abs() < 1e-12);
        assert!(!catalog.estimate("unknown-model-v99", usage).available);
    }

    #[test]
    fn provider_prices_and_explicit_claude_versions_are_not_overwritten_by_aliases() {
        let value = serde_json::json!({
            "claude-opus-9-1": {"input_cost_per_token": 0.000005, "output_cost_per_token": 0.000025},
            "claude-opus-9-1-20290101": {"input_cost_per_token": 0.000007, "output_cost_per_token": 0.000035},
            "provider/claude-opus-9-1": {"input_cost_per_token": 0.000009, "output_cost_per_token": 0.000045},
            "anthropic.claude-opus-9-1-v1": {"input_cost_per_token": 0.000011, "output_cost_per_token": 0.000055}
        });
        let catalog = PricingCatalog::new();
        catalog.apply_remote_prices(parse_litellm_prices(&value));
        for (model, expected) in [
            ("claude-opus-9-1", 0.000005),
            ("claude-opus-9-1-20290101", 0.000007),
            ("provider/claude-opus-9-1", 0.000009),
            ("anthropic.claude-opus-9-1-v1", 0.000011),
        ] {
            assert_eq!(
                catalog.model_pricing(model).unwrap().input_cost_per_token,
                expected,
                "{model}"
            );
        }
        assert!(
            catalog
                .model_pricing("unknown-provider/claude-opus-9-1")
                .is_none()
        );
        assert!(
            catalog
                .model_pricing("unknown-provider/claude-sonnet-4-6")
                .is_none()
        );
    }

    #[test]
    fn non_claude_prices_use_explicit_cache_rates_or_ordinary_input_rate() {
        let value = serde_json::json!({
            "external-plain": {"mode":"completion", "input_cost_per_token":0.000002, "output_cost_per_token":0.000008},
            "external-cached": {"mode":"chat", "input_cost_per_token":0.000002, "output_cost_per_token":0.000008, "cache_read_input_token_cost":0.0000005, "cache_creation_input_token_cost":0.000003, "cache_creation_input_token_cost_above_1hr":0.000004}
        });
        let prices = parse_litellm_prices(&value).unwrap();
        let usage = CacheUsage {
            total_input_tokens: 400,
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_input_tokens: 200,
            cache_creation_5m_input_tokens: 100,
            cache_creation_1h_input_tokens: 100,
            cache_read_input_tokens: 100,
        };
        assert!((prices["external-plain"].estimate(usage) - 0.00088).abs() < 1e-12);
        assert!((prices["external-cached"].estimate(usage) - 0.00103).abs() < 1e-12);
    }

    #[test]
    fn catalog_excludes_non_text_and_invalid_token_prices() {
        let value = serde_json::json!({
            "text": {"mode":"chat", "input_cost_per_token":1.0, "output_cost_per_token":2.0},
            "image": {"mode":"image_generation", "input_cost_per_token":1.0, "output_cost_per_token":2.0},
            "audio": {"mode":"audio_speech", "input_cost_per_token":1.0, "output_cost_per_token":2.0},
            "embedding": {"mode":"embedding", "input_cost_per_token":1.0, "output_cost_per_token":0.0},
            "negative": {"mode":"chat", "input_cost_per_token":-1.0, "output_cost_per_token":2.0},
            "per-request": {"mode":"chat", "input_cost_per_request":1.0}
        });
        let prices = parse_litellm_prices(&value).unwrap();
        assert_eq!(prices.len(), 1);
        assert!(prices.contains_key("text"));
    }

    #[test]
    fn manual_overrides_survive_remote_sync_and_persisted_reload() {
        let catalog = PricingCatalog::new();
        let manual = ModelPricing {
            input_cost_per_token: 0.00001,
            output_cost_per_token: 0.00002,
            ..Default::default()
        };
        catalog.upsert_manual_price("external-v9", manual);
        catalog.upsert_manual_price("private-model", manual);
        let status = catalog.apply_remote_prices(parse_litellm_prices(&serde_json::json!({
            "external-v9": {"mode":"chat", "input_cost_per_token":0.000002, "output_cost_per_token":0.000008}
        })));
        let restored = PricingCatalog::new();
        restored.load_persisted_status(status);
        for model in ["external-v9", "private-model"] {
            assert_eq!(restored.model_pricing(model), Some(manual));
            assert_eq!(
                restored
                    .status()
                    .models
                    .iter()
                    .find(|item| item.model == model)
                    .unwrap()
                    .source
                    .as_deref(),
                Some(MANUAL_PRICING_SOURCE)
            );
        }
    }

    #[test]
    fn failed_or_empty_sync_keeps_last_successful_catalog() {
        let catalog = PricingCatalog::new();
        let status = catalog.apply_remote_prices(parse_litellm_prices(&serde_json::json!({
            "external-v9": {"mode":"chat", "input_cost_per_token":0.000002, "output_cost_per_token":0.000008}
        })));
        for error in [
            Err(anyhow::anyhow!("fixture network failure")),
            parse_litellm_prices(&serde_json::json!({})),
            parse_litellm_prices(&serde_json::json!([])),
        ] {
            let failed = catalog.apply_remote_prices(error);
            assert!(failed.last_error.is_some());
            assert_eq!(failed.last_synced_at, status.last_synced_at);
            assert_eq!(
                catalog
                    .model_pricing("external-v9")
                    .unwrap()
                    .input_cost_per_token,
                0.000002
            );
        }
    }

    #[test]
    fn litellm_one_hour_cache_write_rate_is_read_and_billed() {
        let value = serde_json::json!({
            "claude-opus-5-5": {
                "input_cost_per_token": 0.000004,
                "output_cost_per_token": 0.00002,
                "cache_creation_input_token_cost": 0.000005,
                "cache_creation_input_token_cost_above_1hr": 0.000008,
                "cache_read_input_token_cost": 0.0000002
            }
        });
        let pricing = parse_litellm_prices(&value).unwrap()["claude-opus-5-5"];
        assert_eq!(pricing.cache_creation_1h_input_token_cost, 0.000008);

        let write = |five_minutes: i32, one_hour: i32| CacheUsage {
            total_input_tokens: five_minutes + one_hour,
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: five_minutes + one_hour,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: five_minutes,
            cache_creation_1h_input_tokens: one_hour,
        };
        let five_minute_cost = pricing.estimate(write(1_000_000, 0));
        let one_hour_cost = pricing.estimate(write(0, 1_000_000));
        assert!((five_minute_cost - 5.0).abs() < 1e-9, "{five_minute_cost}");
        assert!((one_hour_cost - 8.0).abs() < 1e-9, "{one_hour_cost}");
        // Mixed writes bill each part at its own rate.
        assert!((pricing.estimate(write(500_000, 500_000)) - 6.5).abs() < 1e-9);
    }

    #[test]
    fn missing_one_hour_rate_bills_two_times_input() {
        let pricing = ModelPricing {
            input_cost_per_token: 0.000003,
            output_cost_per_token: 0.000015,
            cache_creation_input_token_cost: 0.00000375,
            cache_creation_1h_input_token_cost: 0.0,
            cache_read_input_token_cost: 0.0000003,
        };
        assert_eq!(
            pricing.effective_cache_creation_1h_input_token_cost(),
            0.000006
        );
        let usage = CacheUsage {
            total_input_tokens: 1_000_000,
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 1_000_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 1_000_000,
        };
        assert!((pricing.estimate(usage) - 6.0).abs() < 1e-9);
        // Built-in prices carry the 1-hour rate explicitly.
        let builtin = fallback_prices()["claude-sonnet-4-5"];
        assert_eq!(builtin.cache_creation_1h_input_token_cost, 0.000006);
    }
}
