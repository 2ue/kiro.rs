//! 请求 API Key 用量限制共享纯值。

use serde::{Deserialize, Serialize};

/// What a limit counts. Each maps to a standard usage field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyLimitMetric {
    /// Billed amount in USD: `estimatedCostUsd`.
    CostUsd,
    /// Account cost in USD: `accountCostUsd` (upstream raw cost × account multiplier). The
    /// wire name stays `credits` so saved limits keep working.
    Credits,
    /// Input + output + cache read + cache creation tokens.
    Tokens,
}

impl KeyLimitMetric {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CostUsd => "cost_usd",
            Self::Credits => "credits",
            Self::Tokens => "tokens",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CostUsd => "计费金额",
            Self::Credits => "账号成本",
            Self::Tokens => "Token",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyLimitPeriod {
    Daily,
    Monthly,
    Total,
}

impl KeyLimitPeriod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Monthly => "monthly",
            Self::Total => "total",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Daily => "每天",
            Self::Monthly => "每月",
            Self::Total => "累计",
        }
    }
}

/// One limit on a request API key.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyUsageLimit {
    pub metric: KeyLimitMetric,
    pub period: KeyLimitPeriod,
    /// Requests are rejected once usage in the period reaches this value.
    pub limit: f64,
}

// Saved limits are validated to be finite, so equality is total; the key policy that holds
// them is compared with `Eq` to detect config changes.
impl Eq for KeyUsageLimit {}

/// Usage of one finished request, in the three measured units.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct KeyUsageDelta {
    pub cost_usd: f64,
    pub credits: f64,
    pub tokens: f64,
}

impl KeyUsageDelta {
    pub fn get(&self, metric: KeyLimitMetric) -> f64 {
        match metric {
            KeyLimitMetric::CostUsd => self.cost_usd,
            KeyLimitMetric::Credits => self.credits,
            KeyLimitMetric::Tokens => self.tokens,
        }
    }

    pub fn is_empty(&self) -> bool {
        [self.cost_usd, self.credits, self.tokens]
            .iter()
            .all(|value| !value.is_finite() || *value <= 0.0)
    }
}

/// Current usage and limit of one rule, for checks and for the admin page.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyLimitStatus {
    pub metric: KeyLimitMetric,
    pub period: KeyLimitPeriod,
    pub limit: f64,
    pub used: f64,
    pub exceeded: bool,
    /// When the window resets (RFC3339); absent for `total`.
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeyLimitDecision {
    Allowed,
    /// A limit is reached; `retry_after_secs` is time until its window resets, if it does.
    Exceeded {
        status: KeyLimitStatus,
        retry_after_secs: Option<u64>,
    },
    /// Redis could not answer. The key has limits, so the request is rejected.
    Unavailable(String),
}
