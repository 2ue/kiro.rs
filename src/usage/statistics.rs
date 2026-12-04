use super::*;
use crate::common::contracts::platform::Platform;

#[derive(Debug, Clone)]
pub enum UsageStatisticsQuery {
    Summary {
        high_cache_threshold: i32,
    },
    Dashboard {
        timezone: Option<String>,
        high_cache_threshold: i32,
    },
    Windows {
        timezone: Option<String>,
        high_cache_threshold: i32,
    },
    Series {
        timezone: Option<String>,
    },
    Top {
        timezone: Option<String>,
        window_key: Option<String>,
    },
    Breakdown {
        timezone: Option<String>,
        window_key: String,
    },
    AccountBilling {
        timezone: Option<String>,
        window_key: String,
    },
    Overview {
        spec: UsageOverviewSpec,
    },
    AccountLatency {
        spec: UsageOverviewSpec,
        account_id: Option<u64>,
    },
    RouteLatency {
        spec: UsageOverviewSpec,
    },
    AccountRisk {
        query: UsageAccountRiskQuery,
        costs: UsageAccountRiskCostConfig,
    },
}

impl UsageRecorder {
    pub fn platform_statistics(
        &self,
        platform: Platform,
        query: UsageStatisticsQuery,
    ) -> anyhow::Result<Value> {
        let store = self
            .postgres_store
            .clone()
            .ok_or_else(|| anyhow::anyhow!("platform statistics requires PostgreSQL authority"))?;
        self.dashboard_query(
            "platform usage statistics",
            USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
            async move { store.platform_statistics(platform, query).await },
        )
    }
}
