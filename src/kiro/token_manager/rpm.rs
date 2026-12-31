use std::time::{Duration as StdDuration, Instant};

use super::account_state::CredentialEntry;
use crate::model::config::SchedulingJitterConfig;

const RPM_WINDOW: StdDuration = StdDuration::from_secs(60);

/// RPM 抖动带的混合盐，与并发抖动带、后台刷新错峰的盐互相独立，
/// 让同一凭据的 RPM 与并发带宽各自独立分布。
pub(super) const RPM_JITTER_SALT: u64 = 0x2545_f491_4f6c_1dd4;
/// 并发抖动带的混合盐。
pub(super) const CONCURRENCY_JITTER_SALT: u64 = 0x9e37_79b9_7f4a_7c15;

/// 由凭据 id 确定性派生的抖动偏移，范围 `-1000..=1000`（千分比）。
///
/// 整数运算保证跨重启、跨实例一致；`salt` 让同一凭据在不同维度上得到独立偏移。
pub(super) fn jitter_offset_permille(id: u64, salt: u64) -> i32 {
    let mixed = id.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(salt);
    ((mixed >> 33) % 2001) as i32 - 1000
}

/// 在配置值上叠加确定性抖动带：`round(配置值 × (1 + 偏移 × factor))`。
///
/// `0` 值语义保持（0 表示不限制，抖动后仍为 0）；非 0 值抖动后至少为 1。
pub(super) fn apply_jitter_band(value: u32, offset_permille: i32, factor: f64) -> u32 {
    if value == 0 {
        return 0;
    }
    let band = (offset_permille as f64 / 1000.0) * factor.clamp(0.0, 1.0);
    let jittered = (value as f64 * (1.0 + band)).round();
    (jittered.max(1.0).min(u32::MAX as f64)) as u32
}

/// 凭据在该维度上是否应用抖动带；`jitter` 为 `None` 时保持原值。
pub(super) fn jittered_value(
    value: u32,
    id: u64,
    salt: u64,
    jitter: Option<SchedulingJitterConfig>,
) -> u32 {
    match jitter {
        Some(jitter) => apply_jitter_band(
            value,
            jitter_offset_permille(id, salt),
            jitter.clamped_factor(),
        ),
        None => value,
    }
}

pub(super) fn entry_rate_limit_remaining(
    entry: &CredentialEntry,
    global_rpm: u32,
    now: Instant,
    jitter: Option<SchedulingJitterConfig>,
) -> Option<StdDuration> {
    let explicit_remaining = entry
        .rate_limit_available_at
        .and_then(|until| until.checked_duration_since(now));
    let window_remaining = entry_rate_limit_window_remaining(entry, global_rpm, now, jitter);

    match (explicit_remaining, window_remaining) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(super) fn entry_rate_limit_window_remaining(
    entry: &CredentialEntry,
    global_rpm: u32,
    now: Instant,
    jitter: Option<SchedulingJitterConfig>,
) -> Option<StdDuration> {
    let rpm = effective_rpm(entry, global_rpm, jitter);
    if rpm == 0 {
        return None;
    }

    // `selection_events` is in time order (see `record_local_selection`), so the window is a
    // suffix found by binary search. This runs for every account on every dispatch scan; a
    // linear walk over five minutes of selections made a 300-account scan tens of thousands
    // of comparisons under the entries lock.
    let events = &entry.selection_events;
    let first_in_window = events
        .partition_point(|selected_at| now.saturating_duration_since(*selected_at) > RPM_WINDOW);
    let count = events.len() - first_in_window;
    if count < rpm as usize {
        return None;
    }

    events
        .get(first_in_window)
        .and_then(|selected_at| selected_at.checked_add(RPM_WINDOW))
        .and_then(|available_at| available_at.checked_duration_since(now))
}

pub(super) fn effective_rpm(
    entry: &CredentialEntry,
    global_rpm: u32,
    jitter: Option<SchedulingJitterConfig>,
) -> u32 {
    let base = entry.credentials.rpm.unwrap_or(global_rpm);
    jittered_value(base, entry.id, RPM_JITTER_SALT, jitter)
}

pub(super) fn rate_limit_interval_for_rpm(rpm: u32) -> Option<StdDuration> {
    if rpm == 0 {
        return None;
    }

    let millis = (60_000u64 / rpm as u64).max(1);
    Some(StdDuration::from_millis(millis))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::config::SchedulingJitterConfig;

    fn jitter(factor: f64) -> Option<SchedulingJitterConfig> {
        Some(SchedulingJitterConfig {
            enabled: true,
            factor,
        })
    }

    #[test]
    fn apply_jitter_band_keeps_zero_unlimited() {
        assert_eq!(apply_jitter_band(0, 1000, 0.1), 0);
        assert_eq!(apply_jitter_band(0, -1000, 0.1), 0);
    }

    #[test]
    fn apply_jitter_band_rounds_and_stays_positive() {
        assert_eq!(apply_jitter_band(30, 1000, 0.1), 33, "30 × 1.1 = 33");
        assert_eq!(apply_jitter_band(30, -1000, 0.1), 27, "30 × 0.9 = 27");
        assert_eq!(
            apply_jitter_band(1, -1000, 1.0),
            1,
            "非 0 值不会抖成 0（0 是不限流语义）"
        );
        assert_eq!(apply_jitter_band(15, -1000, 0.1), 14, "13.5 四舍五入到 14");
    }

    #[test]
    fn apply_jitter_band_clamps_factor_into_unit_range() {
        assert_eq!(apply_jitter_band(10, 1000, 5.0), 20, "factor 钳到 1.0");
        assert_eq!(
            apply_jitter_band(10, -1000, 5.0),
            1,
            "factor 钳到 1.0，负带宽把值压到下限 1（0 是不限流语义）"
        );
        assert_eq!(
            apply_jitter_band(10, 1000, -3.0),
            10,
            "factor 钳到 0 → 无抖动"
        );
    }

    #[test]
    fn jitter_offset_permille_is_deterministic_bounded_and_salt_separated() {
        for id in 1..500u64 {
            let offset = jitter_offset_permille(id, RPM_JITTER_SALT);
            assert!(
                (-1000..=1000).contains(&offset),
                "id {id} 偏移 {offset} 越界"
            );
            assert_eq!(
                offset,
                jitter_offset_permille(id, RPM_JITTER_SALT),
                "同一凭据偏移必须确定"
            );
        }
        assert_ne!(
            jitter_offset_permille(123, RPM_JITTER_SALT),
            jitter_offset_permille(123, CONCURRENCY_JITTER_SALT),
            "不同维度的盐应产生独立偏移"
        );
    }

    #[test]
    fn jittered_value_falls_back_to_base_without_band() {
        assert_eq!(jittered_value(30, 7, RPM_JITTER_SALT, None), 30);
        assert_eq!(jittered_value(0, 7, RPM_JITTER_SALT, jitter(0.2)), 0);
    }
}
