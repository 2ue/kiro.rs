#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub account: Account,
    pub in_flight: u32,
    #[serde(default)]
    pub dispatched_total: u64,
    pub cooldown_remaining_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<String>,
    pub transient_failure_streak: u32,
    pub transient_failure_ttl_secs: u64,
    pub dispatchable: bool,
    pub skipped_reason: Option<String>,
    /// 被动质量采样视图；主开关关闭或样本为空时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<AccountQualityView>,
}

/// 管理端展示用的质量状态视图。
///
/// 与内部 `AccountQualityState` 分离：内部结构用绝对时间戳，
/// 管理端需要的是"还剩多少秒"这类相对量，且不应随内部字段调整而破坏 API。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountQualityView {
    /// 失败率 EWMA，范围 `0.0..=1.0`。
    pub recent_error_rate: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ewma_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ewma_ms: Option<f64>,
    pub sample_count: u64,
    /// 样本是否已达到参与评分的门槛。
    pub scoring_active: bool,
    /// 是否处于临时避让（降低调度优先级）。
    pub in_probation: bool,
    /// 避让剩余秒数；未避让时为 0。
    pub probation_remaining_secs: u64,
    /// 连续避让层级，用于展示指数退避进展。
    pub probation_level: u32,
    /// 恢复爬坡进度 `0.0..=1.0`；`1.0` 表示已完全恢复。
    pub recovery_progress: f64,
}

impl AccountQualityView {
    pub(crate) fn from_state(
        quality: &AccountQualityState,
        config: &AccountsConfig,
        now_ms: i64,
    ) -> Self {
        let in_probation = quality.is_in_probation(now_ms);
        let probation_remaining_secs = quality
            .probation_until_ms
            .map(|until_ms| until_ms.saturating_sub(now_ms).max(0) as u64 / 1_000)
            .unwrap_or(0);
        let ramp_ms = (config.recovery_ramp_secs as i64).saturating_mul(1_000);
        Self {
            recent_error_rate: quality.recent_error_rate,
            ttft_ewma_ms: quality.ttft_ewma_ms,
            latency_ewma_ms: quality.latency_ewma_ms,
            sample_count: quality.sample_count,
            scoring_active: quality.has_enough_samples(config.quality_min_samples),
            in_probation,
            probation_remaining_secs,
            probation_level: quality.probation_level,
            recovery_progress: quality.recovery_progress(now_ms, ramp_ms),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountsStatusResponse {
    pub accounts: Vec<AccountStatus>,
    #[serde(default)]
    pub summary: AccountsSummary,
    #[serde(default)]
    pub by_platform:
        std::collections::BTreeMap<crate::common::contracts::platform::Platform, AccountsSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountsSummary {
    pub total: usize,
    pub enabled: usize,
    pub dispatchable: usize,
    pub in_cooldown: usize,
    pub auto_disabled: usize,
    pub in_flight_total: u64,
    pub global_in_flight: u64,
    pub queued_requests: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchStatus {
    pub queued_requests: Option<u32>,
    pub global_in_flight: u64,
    pub pending_redis_releases: usize,
    pub coordinator_admission_saturated: u64,
    pub dispatched_total: u64,
    pub dispatch_rate_per_sec: f64,
    pub secs_since_last_dispatch: Option<f64>,
    pub progressing: bool,
}

#[derive(Default)]
pub(crate) struct DispatchCounters {
    pub(crate) total: AtomicU64,
    pub(crate) in_flight: AtomicU64,
    pub(crate) per_account: SyncMutex<HashMap<u64, AtomicU64>>,
    pub(crate) window: SyncMutex<VecDeque<(Instant, u64)>>,
    pub(crate) last_dispatch: SyncMutex<Option<Instant>>,
}

impl DispatchCounters {
    pub(crate) fn record(&self, account_id: u64) {
        let now = Instant::now();
        let mut window = self.window.lock();
        self.total.fetch_add(1, Ordering::Relaxed);
        self.per_account
            .lock()
            .entry(account_id)
            .or_default()
            .fetch_add(1, Ordering::Relaxed);
        *self.last_dispatch.lock() = Some(now);
        while window
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= Duration::from_secs(5))
        {
            window.pop_front();
        }
        if let Some((_, count)) = window
            .back_mut()
            .filter(|(at, _)| now.duration_since(*at) < Duration::from_millis(100))
        {
            *count += 1;
        } else {
            window.push_back((now, 1));
        }
    }

    pub(crate) fn snapshot(
        &self,
        queued_requests: Option<u32>,
        pending_redis_releases: usize,
    ) -> DispatchStatus {
        let now = Instant::now();
        let mut window = self.window.lock();
        while window
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= Duration::from_secs(5))
        {
            window.pop_front();
        }
        let secs_since_last_dispatch = self
            .last_dispatch
            .lock()
            .map(|at| now.duration_since(at).as_secs_f64());
        DispatchStatus {
            queued_requests,
            global_in_flight: self.in_flight.load(Ordering::Relaxed),
            pending_redis_releases,
            coordinator_admission_saturated: 0,
            dispatched_total: self.total.load(Ordering::Relaxed),
            dispatch_rate_per_sec: window.iter().map(|(_, count)| count).sum::<u64>() as f64 / 5.0,
            secs_since_last_dispatch,
            progressing: queued_requests == Some(0)
                || secs_since_last_dispatch.is_some_and(|secs| secs < 5.0),
        }
    }
}

#[cfg(test)]
mod dispatch_observation_tests {
    use super::*;

    #[test]
    fn readyz_dispatch_counts_attempts_and_expires_window_without_losing_total() {
        let counters = Arc::new(DispatchCounters::default());
        counters.record(7);
        counters.record(7);
        counters.record(9);
        let lease = crate::dispatch::InFlightObservation::new(counters.clone());
        let busy = counters.snapshot(Some(1), 2);
        assert_eq!(busy.dispatched_total, 3);
        assert_eq!(busy.dispatch_rate_per_sec, 0.6);
        assert_eq!(busy.global_in_flight, 1);
        assert_eq!(busy.pending_redis_releases, 2);
        assert!(busy.progressing);
        assert_eq!(counters.per_account.lock()[&7].load(Ordering::Relaxed), 2);
        drop(lease);
        let old = Instant::now() - Duration::from_secs(6);
        *counters.last_dispatch.lock() = Some(old);
        *counters.window.lock() = VecDeque::from([(old, 3)]);
        let stalled = counters.snapshot(Some(1), 0);
        assert_eq!(stalled.dispatched_total, 3);
        assert_eq!(stalled.dispatch_rate_per_sec, 0.0);
        assert_eq!(stalled.global_in_flight, 0);
        assert!(!stalled.progressing);
        assert!(counters.snapshot(Some(0), 0).progressing);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountTestResponse {
    pub ok: bool,
    pub status: Option<u16>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}
