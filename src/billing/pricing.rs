use crate::common::contracts::platform::Platform;
use crate::common::contracts::usage::CacheUsage;

pub use crate::common::contracts::pricing::ModelPricing;

/// Anthropic prices a 1-hour cache write at 2x the base input rate (5-minute writes: 1.25x).
const ONE_HOUR_CACHE_WRITE_INPUT_MULTIPLIER: f64 = 2.0;

impl ModelPricing {
    pub fn estimate(self, usage: CacheUsage) -> f64 {
        let creation = usage.cache_creation_input_tokens.max(0);
        let creation_1h = usage.cache_creation_1h_input_tokens.max(0).min(creation);
        let effective = self.effective_for_usage(usage);
        (usage.input_tokens.max(0) as f64 * effective.input_cost_per_token)
            + (usage.output_tokens.max(0) as f64 * effective.output_cost_per_token)
            + ((creation - creation_1h) as f64 * self.cache_creation_input_token_cost)
            + (creation_1h as f64 * self.effective_cache_creation_1h_input_token_cost())
            + (usage.cache_read_input_tokens.max(0) as f64 * effective.cache_read_input_token_cost)
    }

    pub fn estimate_for_platform(self, platform: Platform, mut usage: CacheUsage) -> f64 {
        if platform != Platform::Claude {
            usage.cache_creation_input_tokens = 0;
            usage.cache_creation_5m_input_tokens = 0;
            usage.cache_creation_1h_input_tokens = 0;
        }
        self.estimate(usage)
    }

    pub fn effective_for_usage(mut self, usage: CacheUsage) -> Self {
        let total_input =
            i64::from(usage.input_tokens.max(0)) + i64::from(usage.cache_read_input_tokens.max(0));
        if self
            .tier_threshold_tokens
            .is_some_and(|threshold| total_input > i64::from(threshold))
        {
            self.input_cost_per_token = self
                .input_cost_per_token_above_threshold
                .unwrap_or(self.input_cost_per_token);
            self.output_cost_per_token = self
                .output_cost_per_token_above_threshold
                .unwrap_or(self.output_cost_per_token);
            self.cache_read_input_token_cost = self
                .cache_read_input_token_cost_above_threshold
                .unwrap_or(self.cache_read_input_token_cost);
        }
        self.tier_threshold_tokens = None;
        self.input_cost_per_token_above_threshold = None;
        self.output_cost_per_token_above_threshold = None;
        self.cache_read_input_token_cost_above_threshold = None;
        self
    }

    pub fn for_platform(mut self, platform: Platform) -> Self {
        if platform == Platform::Claude {
            self.with_derived_cache_creation_1h_cost()
        } else {
            self.cache_creation_input_token_cost = 0.0;
            self.cache_creation_1h_input_token_cost = 0.0;
            self
        }
    }

    pub fn validate(self) -> Result<(), String> {
        let prices = [
            self.input_cost_per_token,
            self.output_cost_per_token,
            self.cache_creation_input_token_cost,
            self.cache_creation_1h_input_token_cost,
            self.cache_read_input_token_cost,
        ];
        let tier_prices = [
            self.input_cost_per_token_above_threshold,
            self.output_cost_per_token_above_threshold,
            self.cache_read_input_token_cost_above_threshold,
        ];
        if prices
            .into_iter()
            .chain(tier_prices.into_iter().flatten())
            .any(|price| !price.is_finite() || price < 0.0)
        {
            return Err("模型单价必须为有限非负数".to_string());
        }
        if self
            .tier_threshold_tokens
            .is_some_and(|threshold| threshold <= 0)
        {
            return Err("分档阈值必须大于0".to_string());
        }
        if self.tier_threshold_tokens.is_none() && tier_prices.iter().any(Option::is_some) {
            return Err("分档单价必须指定分档阈值".to_string());
        }
        Ok(())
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

    pub(crate) fn is_usable(self) -> bool {
        self.input_cost_per_token > 0.0 || self.output_cost_per_token > 0.0
    }
}

impl crate::common::contracts::usage::CacheUsage {
    pub fn billable_input_tokens(self) -> i32 {
        self.input_tokens
            .saturating_add(self.cache_creation_input_tokens)
    }
}

#[cfg(test)]
#[path = "g1_pricing_tests.rs"]
mod g1_pricing_tests;
