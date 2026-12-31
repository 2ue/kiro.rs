//! P1-6：出站侧请求节奏平滑（GCRA 式匀速整形，默认关闭）。
//!
//! 与请求准入 `requestAdmission` 的队列语义区分：准入在入站侧排队等待处理资格；
//! 这里只在出站物理发送前为每个请求独立领取一个匀速槽位——没有队列结构，
//! 请求之间不串行等待，各自睡眠到自己的槽位后立即发送。
//!
//! 算法（无突发额度的 GCRA）：进程内维护下一个允许发送的时刻 `next_slot`。
//! 每个请求原子地认领 `max(next_slot, now)` 作为自己的发送时刻，并把
//! `next_slot` 前移一个间隔。长时间空闲后 `next_slot` 落在过去，认领会先把它
//! 拉回 `now`，不积累突发债务；需要等待超过 `max_delay` 的请求直接放行
//! （fail-open），保证"单飞不排队"——平滑永远不会把请求变成有界队列里的
//! 排队者，极端突发只会退化为不平滑，不会无限增加延迟。
//!
//! 睡眠精度说明：槽位计算按微秒进行；实际唤醒受 tokio 定时器粒度影响，
//! 真实间隔只会大于等于目标间隔（对"打散突发"的目标而言是安全的方向）。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::model::config::Config;

/// 开启节奏平滑后的默认发送间隔：1000 微秒（1ms）。
pub const DEFAULT_UPSTREAM_REQUEST_PACING_INTERVAL_MICROS: u64 = 1_000;
/// 开启节奏平滑后的默认单请求最大等待：100000 微秒（100ms）。
pub const DEFAULT_UPSTREAM_REQUEST_PACING_MAX_DELAY_MICROS: u64 = 100_000;

static CLOCK_ANCHOR: OnceLock<Instant> = OnceLock::new();

/// 进程内的单调微秒时钟。只用于槽位间隔计算，不承载绝对时间语义。
fn now_micros() -> u64 {
    let anchor = CLOCK_ANCHOR.get_or_init(Instant::now);
    anchor.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
}

/// 出站请求匀速整形器。参数随运行时配置每次请求同步（热更新生效）。
#[derive(Debug, Default)]
pub struct UpstreamRequestPacer {
    /// 目标间隔（微秒）；0 = 未启用。
    interval_micros: AtomicU64,
    /// 单请求最大等待（微秒）。
    max_delay_micros: AtomicU64,
    /// 下一个允许发送的时刻（微秒单调时钟）。
    next_slot_micros: AtomicU64,
}

impl UpstreamRequestPacer {
    /// 从运行配置同步参数；返回是否启用。
    pub fn configure_from(&self, config: &Config) -> bool {
        let enabled = config.upstream_request_pacing_enabled;
        self.interval_micros.store(
            if enabled {
                config.upstream_request_pacing_interval_micros
            } else {
                0
            },
            Ordering::Relaxed,
        );
        self.max_delay_micros.store(
            if enabled {
                config.upstream_request_pacing_max_delay_micros
            } else {
                0
            },
            Ordering::Relaxed,
        );
        enabled
    }

    /// 认领下一个发送槽位（以给定的当前微秒时刻计算，纯参数化便于单测）。
    ///
    /// 返回 `Some(delay)` 表示本次发送应等待 `delay`（可为 0）；
    /// `None` 表示未启用。等待超过上限时返回 0 延迟直接放行，不占用槽位。
    pub fn claim_slot_at(&self, now: u64) -> Option<Duration> {
        let interval = self.interval_micros.load(Ordering::Relaxed);
        if interval == 0 {
            return None;
        }
        let max_delay = self.max_delay_micros.load(Ordering::Relaxed);
        loop {
            let current = self.next_slot_micros.load(Ordering::Relaxed);
            // 空闲后 current 落在过去：拉回 now，不积累突发债务。
            let start = current.max(now);
            let delay = start - now;
            if delay > max_delay {
                // fail-open：不占槽位直接放行，避免把债务堆给后续请求。
                return Some(Duration::ZERO);
            }
            let next = start.saturating_add(interval);
            match self.next_slot_micros.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(Duration::from_micros(delay)),
                Err(_) => continue,
            }
        }
    }

    /// 认领下一个发送槽位；`None` 表示未启用。
    pub fn claim_send_slot(&self) -> Option<Duration> {
        self.claim_slot_at(now_micros())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pacer(interval_micros: u64, max_delay_micros: u64) -> UpstreamRequestPacer {
        let pacer = UpstreamRequestPacer::default();
        pacer
            .interval_micros
            .store(interval_micros, Ordering::Relaxed);
        pacer
            .max_delay_micros
            .store(max_delay_micros, Ordering::Relaxed);
        pacer
    }

    #[test]
    fn disabled_pacer_returns_none() {
        assert_eq!(pacer(0, 0).claim_slot_at(1_000), None);
    }

    #[test]
    fn first_claim_sends_immediately_and_slots_advance_by_interval() {
        let pacer = pacer(1_000, 100_000);
        // 首个请求立即发送；其后每个并发到达的请求依次排队槽位。
        assert_eq!(pacer.claim_slot_at(5_000), Some(Duration::ZERO));
        assert_eq!(
            pacer.claim_slot_at(5_000),
            Some(Duration::from_micros(1_000))
        );
        assert_eq!(
            pacer.claim_slot_at(5_000),
            Some(Duration::from_micros(2_000))
        );
        assert_eq!(
            pacer.claim_slot_at(5_000),
            Some(Duration::from_micros(3_000))
        );
    }

    #[test]
    fn idle_period_does_not_accumulate_debt() {
        let pacer = pacer(1_000, 100_000);
        assert_eq!(pacer.claim_slot_at(5_000), Some(Duration::ZERO));
        // 槽位已被推到 6000；下一个请求来得晚，无需等待。
        assert_eq!(pacer.claim_slot_at(60_000), Some(Duration::ZERO));
        assert_eq!(
            pacer.claim_slot_at(60_000),
            Some(Duration::from_micros(1_000))
        );
    }

    #[test]
    fn overdue_wait_fails_open_without_consuming_a_slot() {
        let pacer = pacer(1_000, 5_000);
        let now = 10_000;
        let mut spaced = Vec::new();
        for _ in 0..20 {
            match pacer.claim_slot_at(now) {
                Some(delay) if delay.is_zero() => {}
                Some(delay) => spaced.push(delay),
                None => panic!("pacer should be enabled"),
            }
        }
        // 间隔 1000µs、上限 5000µs：恰好 5 个槽位（1000..=5000）被匀速认领，
        // 其余请求 fail-open 立即放行，不排队。
        assert_eq!(
            spaced,
            vec![
                Duration::from_micros(1_000),
                Duration::from_micros(2_000),
                Duration::from_micros(3_000),
                Duration::from_micros(4_000),
                Duration::from_micros(5_000),
            ]
        );
        // fail-open 不推进槽位（仍停在 16000）：晚到的下一个请求只需等满
        // 16000-11000=5000µs，而不是被 fail-open 请求推后的 6000µs。
        let claim = pacer.claim_slot_at(11_000);
        assert_eq!(claim, Some(Duration::from_millis(5)));
    }

    #[test]
    fn slot_times_saturate_without_overflow() {
        let pacer = pacer(u64::MAX, u64::MAX);
        // 槽位推进到 u64::MAX 后 saturating_add 停在原位，不会回绕成"过去"。
        assert_eq!(pacer.claim_slot_at(u64::MAX - 1), Some(Duration::ZERO));
        assert_eq!(
            pacer.claim_slot_at(u64::MAX - 1),
            Some(Duration::from_micros(1))
        );
        assert_eq!(
            pacer.claim_slot_at(u64::MAX - 1),
            Some(Duration::from_micros(1))
        );
    }

    #[test]
    fn configure_from_maps_runtime_config_and_hot_reload() {
        let pacer = UpstreamRequestPacer::default();
        let mut config = Config::default();
        assert!(!pacer.configure_from(&config));
        assert_eq!(pacer.claim_send_slot(), None);

        config.upstream_request_pacing_enabled = true;
        assert!(pacer.configure_from(&config));
        assert!(pacer.claim_send_slot().is_some());

        // 运行时关闭开关后立即回到零开销直通。
        config.upstream_request_pacing_enabled = false;
        assert!(!pacer.configure_from(&config));
        assert_eq!(pacer.claim_send_slot(), None);
    }
}
