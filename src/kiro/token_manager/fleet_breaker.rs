//! 舰队级风控熔断（1h 滑窗防连坐）。
//!
//! vm2api `credential-health/breaker.rs` 语义的本地化移植：滑动窗口内统计"风控类事故"
//! （上游风控禁用、CYBER 拒答、429 临时风控转冷却），同一凭据窗口内只计一次；出过事故的
//! 凭据数达到 `max(minIncidents, 账号数 / accountDivisor)` 时触发熔断——暂停后续自动隔离
//! （风控禁用）动作并转人工，防止单一上游策略变化或连坐式误报把整池账号一起禁掉。
//!
//! 与冷却体系、`local_pool_risk_circuit` 完全解耦：不拦请求、不写冷却状态、不参与
//! 调度资格判断，只停"自动禁用"这一类动作；窗口内事故老化后自动恢复关闭。
//! 状态只存进程内，与 `local_pool_risk_circuit` 同级。

use std::collections::HashMap;
use std::time::{Duration as StdDuration, Instant};

use crate::model::config::FleetRiskBreakerConfig;

/// 进程内滑动窗口状态。
///
/// 事故按凭据去重：同一凭据窗口内再次上报只刷新时间戳、不增加计数，
/// 并发请求在同一被风控账号上的重复报告不会把计数撑爆。
#[derive(Debug, Default)]
pub(super) struct FleetRiskBreaker {
    /// 窗口内每个出过事故的凭据 -> 最近一次事故时间。
    incidents: HashMap<u64, Instant>,
}

impl FleetRiskBreaker {
    /// 淘汰窗口外的事故。
    pub(super) fn prune(&mut self, now: Instant, window: StdDuration) {
        self.incidents
            .retain(|_, at| now.saturating_duration_since(*at) <= window);
    }

    /// 记录一次事故（同凭据幂等刷新时间戳）。
    pub(super) fn record(&mut self, id: u64, now: Instant) {
        self.incidents.insert(id, now);
    }

    /// 窗口内出过事故的不同凭据数。
    pub(super) fn distinct_count(&self) -> usize {
        self.incidents.len()
    }

    /// 熔断是否打开：事故凭据数达到阈值。
    pub(super) fn is_open(&self, threshold: usize) -> bool {
        self.incidents.len() >= threshold.max(1)
    }
}

/// 在持锁状态下记录一次事故并返回记录后的熔断状态。
///
/// 调用方负责先用 `FleetRiskBreakerConfig::threshold_for` 算好阈值；这里只碰
/// breaker 自身的锁，不触碰 entries 锁（锁序：entries → breaker）。
pub(super) fn record_incident(
    breaker: &mut FleetRiskBreaker,
    id: u64,
    now: Instant,
    config: &FleetRiskBreakerConfig,
    threshold: usize,
) -> bool {
    let window = StdDuration::from_secs(config.window_secs.max(1));
    breaker.prune(now, window);
    let was_open = breaker.is_open(threshold);
    breaker.record(id, now);
    let is_open = breaker.is_open(threshold);
    if !was_open && is_open {
        tracing::error!(
            credential_id = id,
            distinct_incidents = breaker.distinct_count(),
            threshold,
            window_secs = config.window_secs,
            "舰队级风控熔断已触发：滑窗内风控类事故达到阈值，自动隔离已暂停，转人工处理"
        );
    } else if was_open && !is_open {
        tracing::info!(
            credential_id = id,
            distinct_incidents = breaker.distinct_count(),
            threshold,
            "舰队级风控熔断解除：滑窗内风控类事故已回落到阈值以下"
        );
    }
    is_open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> FleetRiskBreakerConfig {
        FleetRiskBreakerConfig::default()
    }

    #[test]
    fn record_is_deduped_per_credential() {
        let mut breaker = FleetRiskBreaker::default();
        let now = Instant::now();
        breaker.record(1, now);
        breaker.record(1, now + StdDuration::from_secs(1));
        breaker.record(2, now + StdDuration::from_secs(2));
        assert_eq!(breaker.distinct_count(), 2);
    }

    #[test]
    fn incidents_expire_after_window() {
        let mut breaker = FleetRiskBreaker::default();
        let now = Instant::now();
        let window = StdDuration::from_secs(config().window_secs);
        breaker.record(1, now);
        breaker.record(2, now);
        breaker.prune(now + window + StdDuration::from_secs(1), window);
        assert_eq!(breaker.distinct_count(), 0);
        assert!(!breaker.is_open(config().threshold_for(100)));
    }

    #[test]
    fn threshold_is_max_of_min_incidents_and_account_division() {
        let cfg = config();
        assert_eq!(cfg.threshold_for(0), 5);
        assert_eq!(cfg.threshold_for(45), 5);
        assert_eq!(cfg.threshold_for(50), 5);
        assert_eq!(cfg.threshold_for(51), 5); // 51/10 = 5
        assert_eq!(cfg.threshold_for(60), 6);
        assert_eq!(cfg.threshold_for(200), 20);
    }

    #[test]
    fn threshold_respects_configured_divisor_and_floor() {
        let mut cfg = config();
        cfg.min_incidents = 3;
        cfg.account_divisor = 4;
        assert_eq!(cfg.threshold_for(8), 3);
        assert_eq!(cfg.threshold_for(16), 4);
        // 除数为 0 时按 1 处理，阈值退化为账号数。
        cfg.account_divisor = 0;
        assert_eq!(cfg.threshold_for(7), 7);
    }

    #[test]
    fn opens_at_threshold_and_recovers_when_incidents_age_out() {
        let cfg = config();
        let threshold = cfg.threshold_for(30);
        assert_eq!(threshold, 5);
        let mut breaker = FleetRiskBreaker::default();
        let now = Instant::now();
        let window = StdDuration::from_secs(cfg.window_secs);
        for id in 1..5 {
            assert!(!record_incident(&mut breaker, id, now, &cfg, threshold));
        }
        // 第 5 个不同凭据的事故触发熔断。
        assert!(record_incident(&mut breaker, 5, now, &cfg, threshold));
        // 同一凭据重复上报不改变状态。
        assert!(record_incident(&mut breaker, 5, now, &cfg, threshold));
        // 事故老化后恢复关闭。
        breaker.prune(now + window + StdDuration::from_secs(1), window);
        assert!(!record_incident(
            &mut breaker,
            9,
            now + window + StdDuration::from_secs(1),
            &cfg,
            threshold
        ));
    }
}
