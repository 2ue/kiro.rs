use serde::{Deserialize, Serialize};

use super::usage::CacheUsage;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawUsageSource {
    #[default]
    LegacyMax,
    UpstreamLast,
    UpstreamLastMaxCost,
}

#[derive(Debug, Clone, Default)]
pub struct ObservedUpstreamUsage {
    pub(crate) usage: Option<CacheUsage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsagePatch {
    pub input: Option<i32>,
    pub output: Option<i32>,
    pub read: Option<i32>,
    pub total: Option<i32>,
    pub short: Option<i32>,
    pub long: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSlot {
    TopLevel,
    Message,
    Delta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitKind {
    Observe,
    Commit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageSlotValue {
    pub slot: UsageSlot,
    pub commit: CommitKind,
    pub usage: Option<CacheUsage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageSlots {
    pub values: Vec<UsageSlotValue>,
}

#[derive(Debug, Clone, Copy)]
pub struct NormalizedUsageValue {
    pub usage: Option<CacheUsage>,
    pub changed: bool,
}

impl RawUsageSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LegacyMax => "legacy_max",
            Self::UpstreamLast => "upstream_last",
            Self::UpstreamLastMaxCost => "upstream_last_max_cost",
        }
    }

    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "legacy_max" => Ok(Self::LegacyMax),
            "upstream_last" => Ok(Self::UpstreamLast),
            "upstream_last_max_cost" => Ok(Self::UpstreamLastMaxCost),
            _ => anyhow::bail!("raw_usage_source 值无效: {value}"),
        }
    }
}
