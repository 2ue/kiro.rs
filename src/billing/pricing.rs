use crate::common::contracts::usage::CacheUsage;

pub use crate::common::contracts::pricing::ModelPricing;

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
