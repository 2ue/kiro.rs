use serde::{Deserialize, Serialize};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_threshold_tokens: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_token_above_threshold: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_token_above_threshold: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_token_cost_above_threshold: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct RemoteModelCandidate {
    pub model: String,
    pub max_input_tokens: Option<i32>,
    pub max_output_tokens: Option<i32>,
    pub supports_prompt_caching: Option<bool>,
    pub supports_vision: bool,
    pub has_pricing: bool,
}
