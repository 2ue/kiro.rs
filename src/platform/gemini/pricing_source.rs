use super::models::normalize;
use crate::common::contracts::pricing::{ModelPricing, RemoteModelCandidate};
use crate::platform::pricing::PricingSource;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiPricingSource;
pub(crate) static GEMINI_PRICING_SOURCE: GeminiPricingSource = GeminiPricingSource;
const SOURCE: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

fn valid_price(value: &Value, field: &str) -> Option<f64> {
    value
        .get(field)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value >= 0.0)
}
fn pricing(entry: &Value) -> Option<ModelPricing> {
    let input = valid_price(entry, "input_cost_per_token")?;
    let output = valid_price(entry, "output_cost_per_token")?;
    let high_input = valid_price(entry, "input_cost_per_token_above_200k_tokens");
    let high_output = valid_price(entry, "output_cost_per_token_above_200k_tokens");
    let high_read = valid_price(entry, "cache_read_input_token_cost_above_200k_tokens");
    Some(ModelPricing {
        input_cost_per_token: input,
        output_cost_per_token: output,
        cache_creation_input_token_cost: 0.0,
        cache_creation_1h_input_token_cost: 0.0,
        cache_read_input_token_cost: valid_price(entry, "cache_read_input_token_cost")
            .unwrap_or(0.0),
        tier_threshold_tokens: (high_input.is_some()
            || high_output.is_some()
            || high_read.is_some())
        .then_some(200_000),
        input_cost_per_token_above_threshold: high_input,
        output_cost_per_token_above_threshold: high_output,
        cache_read_input_token_cost_above_threshold: high_read,
    })
}
fn entries(value: &Value) -> impl Iterator<Item = (&str, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, entry)| {
            let provider = entry.get("litellm_provider").and_then(Value::as_str);
            let mode = entry.get("mode").and_then(Value::as_str);
            (provider == Some("gemini") && mode == Some("chat")).then_some((key.as_str(), entry))
        })
}
fn remote_id(key: &str) -> String {
    let key = key.trim().to_ascii_lowercase();
    normalize(key.strip_prefix("gemini/").unwrap_or(&key))
}

fn preferred_entries(value: &Value) -> BTreeMap<String, &Value> {
    let mut selected: BTreeMap<String, ((u8, String), &Value)> = BTreeMap::new();
    for (key, entry) in entries(value) {
        let model = remote_id(key);
        if model.is_empty() || model.contains('/') {
            continue;
        }
        let rank = if key == model {
            0
        } else if key == format!("gemini/{model}") {
            1
        } else {
            2
        };
        let priority = (rank, key.to_string());
        if selected
            .get(&model)
            .is_some_and(|(current, _)| *current <= priority)
        {
            continue;
        }
        selected.insert(model, (priority, entry));
    }
    selected
        .into_iter()
        .map(|(model, (_, entry))| (model, entry))
        .collect()
}
impl PricingSource for GeminiPricingSource {
    fn source_url(&self) -> &'static str {
        SOURCE
    }
    fn remote_source(&self) -> &'static str {
        "litellm"
    }
    fn fallback_source(&self) -> &'static str {
        "built-in"
    }
    fn manual_source(&self) -> &'static str {
        "manual"
    }
    fn fallback_prices(&self) -> HashMap<String, ModelPricing> {
        HashMap::new()
    }
    fn model_candidates(&self, model: &str) -> Vec<String> {
        let model = normalize(model);
        vec![model.clone(), format!("gemini/{model}")]
    }
    fn sync_candidates(&self, models: Vec<String>) -> BTreeSet<String> {
        models
            .into_iter()
            .map(|model| normalize(&model))
            .filter(|model| !model.is_empty())
            .collect()
    }
    fn canonical_model(&self, model: &str) -> String {
        normalize(model)
    }
    fn parse_prices(
        &self,
        value: &Value,
        candidates: &BTreeSet<String>,
    ) -> anyhow::Result<HashMap<String, ModelPricing>> {
        anyhow::ensure!(value.is_object(), "pricing payload is not an object");
        let mut prices = HashMap::new();
        for (model, entry) in preferred_entries(value) {
            if candidates.contains(&model)
                && let Some(price) = pricing(entry)
            {
                prices.insert(model, price);
            }
        }
        anyhow::ensure!(
            !prices.is_empty(),
            "pricing payload did not contain candidate models"
        );
        Ok(prices)
    }
    fn parse_model_candidates(&self, value: &Value) -> Vec<RemoteModelCandidate> {
        preferred_entries(value)
            .into_iter()
            .map(|(model, entry)| {
                let limit = |field| {
                    entry
                        .get(field)
                        .and_then(Value::as_i64)
                        .filter(|n| *n > 0 && *n <= i64::from(i32::MAX))
                        .map(|n| n as i32)
                };
                RemoteModelCandidate {
                    model,
                    max_input_tokens: limit("max_input_tokens"),
                    max_output_tokens: limit("max_output_tokens"),
                    supports_prompt_caching: entry
                        .get("supports_prompt_caching")
                        .and_then(Value::as_bool),
                    supports_vision: entry
                        .get("supports_vision")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    has_pricing: pricing(entry).is_some(),
                }
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "tests/pricing_source.rs"]
mod tests;
