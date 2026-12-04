use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::common::contracts::pricing::{ModelPricing, RemoteModelCandidate};
use crate::platform::pricing::PricingSource;
fn normalize_pricing_model_id(model: &str) -> String {
    crate::common::model_id::normalize_model_id(model).unwrap_or_default()
}

pub const DEFAULT_PRICING_SOURCE_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

pub const FALLBACK_SOURCE: &str = "built-in";
pub const LITELLM_SOURCE: &str = "litellm";
pub const MANUAL_PRICING_SOURCE: &str = "manual";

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

pub fn canonical_pricing_model(model: &str) -> String {
    let model = normalize_pricing_model_id(model);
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

pub(crate) fn parse_litellm_prices(
    value: &serde_json::Value,
    candidate_models: &BTreeSet<String>,
) -> anyhow::Result<HashMap<String, ModelPricing>> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("pricing payload is not an object"))?;
    let mut prices = HashMap::new();
    for model in candidate_models {
        if let Some(entry) = find_litellm_entry(object, &model) {
            if let Some(pricing) = pricing_from_entry(entry) {
                prices.insert(model.clone(), pricing);
            }
        }
    }

    if prices.is_empty() {
        anyhow::bail!("pricing payload did not contain candidate models");
    }

    Ok(prices)
}

fn find_litellm_entry<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    canonical_model: &str,
) -> Option<&'a serde_json::Value> {
    for key in litellm_candidate_keys(canonical_model) {
        if let Some(value) = object.get(&key) {
            return Some(value);
        }
    }
    None
}

pub(crate) fn litellm_candidate_keys(canonical_model: &str) -> Vec<String> {
    let dotted = canonical_model.replace('-', ".");
    let mut keys = vec![
        canonical_model.to_string(),
        dotted.clone(),
        format!("anthropic.{}", canonical_model),
        format!("anthropic.{}", dotted),
    ];
    match canonical_model {
        "claude-haiku-4-5" => {
            keys.push("claude-haiku-4-5-20251001".to_string());
            keys.push("anthropic.claude-haiku-4-5-20251001-v1:0".to_string());
        }
        "claude-sonnet-4-5" => {
            keys.push("claude-sonnet-4-5-20250929".to_string());
            keys.push("anthropic.claude-sonnet-4-5-20250929-v1:0".to_string());
        }
        "claude-opus-4-5" => {
            keys.push("claude-opus-4-5-20251101".to_string());
            keys.push("anthropic.claude-opus-4-5-20251101-v1:0".to_string());
        }
        "claude-opus-4-6" => {
            keys.push("claude-opus-4-6-20260205".to_string());
            keys.push("anthropic.claude-opus-4-6-v1".to_string());
        }
        "claude-opus-4-7" => {
            keys.push("claude-opus-4-7-20260416".to_string());
            keys.push("anthropic.claude-opus-4-7".to_string());
        }
        "claude-sonnet-4-6" => {
            keys.push("anthropic.claude-sonnet-4-6".to_string());
        }
        _ => {}
    }
    let mut deduped = Vec::with_capacity(keys.len());
    for key in keys {
        if !deduped.contains(&key) {
            deduped.push(key);
        }
    }
    deduped
}

pub(crate) fn pricing_sync_candidates(
    models: impl IntoIterator<Item = String>,
) -> BTreeSet<String> {
    let mut candidates = BTreeSet::new();
    for model in models {
        for candidate in pricing_model_candidates(&model) {
            candidates.insert(candidate);
        }
    }
    if candidates.is_empty() {
        candidates.extend(default_pricing_models());
    }
    candidates
}

fn pricing_model_candidates(model: &str) -> Vec<String> {
    let normalized = normalize_pricing_model_id(model);
    if normalized.is_empty() {
        return Vec::new();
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

fn pricing_from_entry(value: &serde_json::Value) -> Option<ModelPricing> {
    let pricing = ModelPricing {
        tier_threshold_tokens: None,
        input_cost_per_token_above_threshold: None,
        output_cost_per_token_above_threshold: None,
        cache_read_input_token_cost_above_threshold: None,
        input_cost_per_token: number_field(value, "input_cost_per_token")?,
        output_cost_per_token: number_field(value, "output_cost_per_token")?,
        cache_creation_input_token_cost: number_field(value, "cache_creation_input_token_cost")
            .unwrap_or_else(|| number_field(value, "input_cost_per_token").unwrap_or(0.0) * 1.25),
        cache_creation_1h_input_token_cost: number_field(
            value,
            "cache_creation_input_token_cost_above_1hr",
        )
        .unwrap_or(0.0),
        cache_read_input_token_cost: number_field(value, "cache_read_input_token_cost")
            .unwrap_or_else(|| number_field(value, "input_cost_per_token").unwrap_or(0.0) * 0.1),
    }
    .with_derived_cache_creation_1h_cost();
    pricing.is_usable().then_some(pricing)
}

fn number_field(value: &serde_json::Value, field: &str) -> Option<f64> {
    value.get(field).and_then(serde_json::Value::as_f64)
}

fn default_pricing_models() -> BTreeSet<String> {
    [
        "claude-haiku-4-5",
        "claude-sonnet-4-5",
        "claude-sonnet-4-6",
        "claude-opus-4-5",
        "claude-opus-4-6",
        "claude-opus-4-7",
    ]
    .into_iter()
    .map(ToString::to_string)
    .collect()
}

pub(crate) fn fallback_prices() -> HashMap<String, ModelPricing> {
    BTreeMap::from([
        (
            "claude-haiku-4-5",
            ModelPricing {
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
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
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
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
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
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
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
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
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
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
                tier_threshold_tokens: None,
                input_cost_per_token_above_threshold: None,
                output_cost_per_token_above_threshold: None,
                cache_read_input_token_cost_above_threshold: None,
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

#[derive(Debug)]
pub struct ClaudePricingSource;

pub static CLAUDE_PRICING_SOURCE: ClaudePricingSource = ClaudePricingSource;

impl PricingSource for ClaudePricingSource {
    fn source_url(&self) -> &'static str {
        DEFAULT_PRICING_SOURCE_URL
    }
    fn remote_source(&self) -> &'static str {
        LITELLM_SOURCE
    }
    fn fallback_source(&self) -> &'static str {
        FALLBACK_SOURCE
    }
    fn manual_source(&self) -> &'static str {
        MANUAL_PRICING_SOURCE
    }
    fn fallback_prices(&self) -> HashMap<String, ModelPricing> {
        fallback_prices()
    }
    fn model_candidates(&self, model: &str) -> Vec<String> {
        pricing_model_candidates(model)
    }
    fn sync_candidates(&self, models: Vec<String>) -> BTreeSet<String> {
        pricing_sync_candidates(models)
    }
    fn canonical_model(&self, model: &str) -> String {
        canonical_pricing_model(model)
    }
    fn parse_prices(
        &self,
        value: &serde_json::Value,
        candidate_models: &BTreeSet<String>,
    ) -> anyhow::Result<HashMap<String, ModelPricing>> {
        parse_litellm_prices(value, candidate_models)
    }
    fn parse_model_candidates(&self, value: &serde_json::Value) -> Vec<RemoteModelCandidate> {
        parse_remote_model_candidates(value)
    }
}
