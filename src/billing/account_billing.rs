use serde::{Deserialize, Serialize};

use crate::common::contracts::upstream_usage::RawUsageSource;
use crate::common::contracts::usage::CacheUsage;

use super::catalog::PricingCatalog;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
pub struct AccountUsageSnapshot {
    pub total_input_tokens: i32,
    pub input_tokens: i32,
    pub billable_input_tokens: i32,
    pub output_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", from = "AccountBillingWire")]
pub struct AccountBilling {
    #[serde(default, skip_serializing)]
    pub raw_cost_present: bool,
    #[serde(default, skip_serializing)]
    pub reported_cost_present: bool,
    #[serde(default, skip_serializing)]
    pub raw_cost_usage_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_input_tokens: Option<i32>,
    /// 上游实际返回的模型，只用于写用量记录顶层的 `upstreamResponseModel`，不随计费明细保存。
    #[serde(skip)]
    pub upstream_response_model: Option<String>,
    #[serde(skip)]
    pub raw_upstream_usage: Option<serde_json::Value>,
    #[serde(default)]
    pub raw_usage_source: crate::common::contracts::upstream_usage::RawUsageSource,
    pub raw_usage: AccountUsageSnapshot,
    pub raw_cost_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub shaped_usage: AccountUsageSnapshot,
    pub reported_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub usage_projection_applied: bool,
    pub raw_cost_usd: f64,
    #[serde(default)]
    pub shaped_cost_usd: f64,
    #[serde(default)]
    pub uplifted_cost_usd: f64,
    #[serde(default)]
    pub profit_usd: f64,
    #[serde(default)]
    pub reported_cost_usd: f64,
    #[serde(default)]
    pub billable_cost_usd: f64,
    #[serde(default)]
    pub cost_floor_delta_usd: f64,
    #[serde(default)]
    pub cost_floor_applied: bool,
    pub pricing_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_model: Option<String>,
    pub usage_projection_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_response_mode: Option<String>,
    #[serde(default)]
    pub usage_estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_estimate_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_candidate_path: Option<String>,
    #[serde(default)]
    pub body_usage_projection_applied: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountBillingWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_cost_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_cost_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_cost_usage_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_input_tokens: Option<i32>,
    /// 上游实际返回的模型，只用于写用量记录顶层的 `upstreamResponseModel`，不随计费明细保存。
    #[serde(skip)]
    pub upstream_response_model: Option<String>,
    #[serde(default)]
    pub raw_usage_source: crate::common::contracts::upstream_usage::RawUsageSource,
    pub raw_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub raw_cost_usage: Option<AccountUsageSnapshot>,
    #[serde(default)]
    pub shaped_usage: AccountUsageSnapshot,
    pub reported_usage: AccountUsageSnapshot,
    #[serde(default)]
    pub usage_projection_applied: bool,
    #[serde(default)]
    pub raw_cost_usd: Option<f64>,
    #[serde(default)]
    pub shaped_cost_usd: f64,
    #[serde(default)]
    pub uplifted_cost_usd: f64,
    #[serde(default)]
    pub profit_usd: f64,
    #[serde(default)]
    pub reported_cost_usd: Option<f64>,
    #[serde(default)]
    pub billable_cost_usd: f64,
    #[serde(default)]
    pub cost_floor_delta_usd: f64,
    #[serde(default)]
    pub cost_floor_applied: bool,
    pub pricing_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_model: Option<String>,
    pub usage_projection_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_response_mode: Option<String>,
    #[serde(default)]
    pub usage_estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_estimate_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_candidate_path: Option<String>,
    #[serde(default)]
    pub body_usage_projection_applied: bool,
}

impl From<AccountBillingWire> for AccountBilling {
    fn from(value: AccountBillingWire) -> Self {
        Self {
            raw_cost_present: value
                .raw_cost_present
                .unwrap_or(value.raw_cost_usd.is_some()),
            reported_cost_present: value
                .reported_cost_present
                .unwrap_or(value.reported_cost_usd.is_some()),
            raw_cost_usage_present: value
                .raw_cost_usage_present
                .unwrap_or(value.raw_cost_usage.is_some()),
            request_input_tokens: value.request_input_tokens,
            upstream_response_model: value.upstream_response_model,
            raw_upstream_usage: None,
            raw_usage_source: value.raw_usage_source,
            raw_usage: value.raw_usage,
            raw_cost_usage: value.raw_cost_usage.unwrap_or(value.raw_usage),
            shaped_usage: value.shaped_usage,
            reported_usage: value.reported_usage,
            usage_projection_applied: value.usage_projection_applied,
            raw_cost_usd: value.raw_cost_usd.unwrap_or_default(),
            shaped_cost_usd: value.shaped_cost_usd,
            uplifted_cost_usd: value.uplifted_cost_usd,
            profit_usd: value.profit_usd,
            reported_cost_usd: value.reported_cost_usd.unwrap_or_default(),
            billable_cost_usd: value.billable_cost_usd,
            cost_floor_delta_usd: value.cost_floor_delta_usd,
            cost_floor_applied: value.cost_floor_applied,
            pricing_available: value.pricing_available,
            pricing_model: value.pricing_model,
            usage_projection_mode: value.usage_projection_mode,
            stream_response_mode: value.stream_response_mode,
            usage_estimated: value.usage_estimated,
            usage_estimate_reason: value.usage_estimate_reason,
            usage_candidate_path: value.usage_candidate_path,
            body_usage_projection_applied: value.body_usage_projection_applied,
        }
    }
}

impl AccountBilling {
    pub fn effective_shaped_cost_usd(&self) -> f64 {
        if self.pricing_available && self.shaped_cost_usd == 0.0 && self.reported_cost_usd > 0.0 {
            self.reported_cost_usd
        } else {
            self.shaped_cost_usd
        }
    }

    pub fn effective_uplifted_cost_usd(&self) -> f64 {
        if self.pricing_available && self.uplifted_cost_usd == 0.0 && self.reported_cost_usd > 0.0 {
            self.reported_cost_usd
        } else {
            self.uplifted_cost_usd
        }
    }

    pub fn effective_profit_usd(&self) -> f64 {
        self.effective_uplifted_cost_usd() - self.raw_cost_usd
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BillingInput<'a> {
    pub pricing_model: &'a str,
    pub request_input_tokens: Option<i32>,
    pub raw_usage: CacheUsage,
    pub raw_cost_usage: CacheUsage,
    pub shaped_usage: CacheUsage,
    pub reported_usage: CacheUsage,
    pub usage_projection_applied: bool,
    pub raw_usage_source: RawUsageSource,
    pub usage_projection_mode: &'a str,
}

pub fn account_billing_for_platform(
    pricing_catalog: &PricingCatalog,
    platform: crate::common::contracts::platform::Platform,
    input: BillingInput<'_>,
) -> AccountBilling {
    let BillingInput {
        pricing_model,
        request_input_tokens,
        raw_usage,
        raw_cost_usage,
        shaped_usage,
        reported_usage,
        usage_projection_applied,
        raw_usage_source,
        usage_projection_mode,
    } = input;
    let raw_estimate =
        pricing_catalog.estimate_for_platform(platform, pricing_model, raw_cost_usage);
    let shaped_estimate =
        pricing_catalog.estimate_for_platform(platform, pricing_model, shaped_usage);
    let reported_estimate =
        pricing_catalog.estimate_for_platform(platform, pricing_model, reported_usage);
    let pricing_available =
        raw_estimate.available && shaped_estimate.available && reported_estimate.available;
    let raw_cost_usd = if pricing_available {
        raw_estimate.cost_usd
    } else {
        0.0
    };
    let shaped_cost_usd = if pricing_available {
        shaped_estimate.cost_usd
    } else {
        0.0
    };
    let reported_cost_usd = if pricing_available {
        reported_estimate.cost_usd
    } else {
        0.0
    };
    let uplifted_cost_usd = reported_cost_usd;
    let profit_usd = uplifted_cost_usd - raw_cost_usd;

    AccountBilling {
        raw_cost_present: true,
        reported_cost_present: true,
        raw_cost_usage_present: true,
        request_input_tokens: request_input_tokens.map(|tokens| tokens.max(0)),
        upstream_response_model: None,
        raw_upstream_usage: None,
        raw_usage_source,
        raw_usage: external_usage_snapshot(raw_usage),
        raw_cost_usage: external_usage_snapshot(raw_cost_usage),
        shaped_usage: external_usage_snapshot(shaped_usage),
        reported_usage: external_usage_snapshot(reported_usage),
        usage_projection_applied,
        raw_cost_usd,
        shaped_cost_usd,
        uplifted_cost_usd,
        profit_usd,
        reported_cost_usd,
        billable_cost_usd: uplifted_cost_usd,
        cost_floor_delta_usd: (raw_cost_usd - uplifted_cost_usd).max(0.0),
        cost_floor_applied: pricing_available && uplifted_cost_usd < raw_cost_usd,
        pricing_available,
        pricing_model: Some(reported_estimate.model),
        usage_projection_mode: usage_projection_mode.to_string(),
        stream_response_mode: None,
        usage_estimated: false,
        usage_estimate_reason: None,
        usage_candidate_path: None,
        body_usage_projection_applied: usage_projection_applied,
    }
}

pub fn external_usage_snapshot(usage: CacheUsage) -> AccountUsageSnapshot {
    AccountUsageSnapshot {
        total_input_tokens: usage.total_input_tokens,
        input_tokens: usage.input_tokens,
        billable_input_tokens: usage.billable_input_tokens(),
        output_tokens: usage.output_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
        cache_creation_5m_input_tokens: usage.cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens,
    }
}
