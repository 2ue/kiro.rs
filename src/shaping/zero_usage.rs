use crate::common::contracts::usage::CacheUsage;
use crate::config::{
    ReportedUsagePathPolicy, ZeroUsageFallback, ZeroUsageRepairPolicy, ZeroUsageSidePolicy,
};

/// 本次修了哪一侧；用于标记估算与写原因。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ZeroUsageRepairOutcome {
    pub(crate) input: bool,
    pub(crate) output: bool,
}

impl ZeroUsageRepairOutcome {
    pub(crate) fn any(self) -> bool {
        self.input || self.output
    }

    pub(crate) fn reason(self) -> &'static str {
        match (self.input, self.output) {
            (true, true) => "zero_upstream_input_output",
            (true, false) => "zero_upstream_input",
            _ => "zero_upstream_output",
        }
    }
}

/// 路由最终输出上限：先扣掉最大扣减量，保证不超过任何一次抖动后的有效上限。
pub(crate) fn final_output_cap(policy: &ReportedUsagePathPolicy) -> Option<i32> {
    (policy.enabled && policy.final_output_guard_enabled && policy.final_output_max_tokens > 0)
        .then(|| {
            let jitter = policy
                .final_output_jitter_min_tokens
                .max(policy.final_output_jitter_max_tokens)
                .max(0);
            policy.final_output_max_tokens.saturating_sub(jitter).max(1)
        })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ZeroUsageRepairValues {
    pub(crate) outcome: ZeroUsageRepairOutcome,
    pub(crate) input: Option<i32>,
    pub(crate) output: Option<i32>,
}

pub(crate) fn repair(
    merged: CacheUsage,
    request_input_tokens: impl FnOnce() -> i32,
    output_estimate: i32,
    policy: &ZeroUsageRepairPolicy,
    output_cap: Option<i32>,
) -> ZeroUsageRepairValues {
    let mut repaired = ZeroUsageRepairValues::default();
    let input_total = merged
        .input_tokens
        .max(0)
        .saturating_add(merged.cache_read_input_tokens.max(0))
        .saturating_add(merged.cache_creation_input_tokens.max(0));
    let output_estimate = output_estimate.max(0);
    let mut input_for_ratio = input_total;
    if policy.input.enabled && input_total <= 0 {
        let value = resolve_side(
            request_input_tokens(),
            &policy.input,
            merged.output_tokens.max(output_estimate),
            None,
        );
        if value > 0 {
            repaired.input = Some(value);
            input_for_ratio = value;
            repaired.outcome.input = true;
        }
    }
    if policy.output.enabled && merged.output_tokens <= 0 {
        let value = resolve_side(output_estimate, &policy.output, input_for_ratio, output_cap);
        if value > 0 {
            repaired.output = Some(value);
            repaired.outcome.output = true;
        }
    }
    repaired
}

fn resolve_side(estimate: i32, side: &ZeroUsageSidePolicy, other: i32, cap: Option<i32>) -> i32 {
    let min = side.min_tokens.max(1);
    let max = side.max_tokens.max(min);
    let value = if estimate > 0 {
        estimate
    } else {
        match side.fallback {
            ZeroUsageFallback::Keep => 0,
            ZeroUsageFallback::Range => fastrand::i32(min..=max),
            ZeroUsageFallback::Ratio => {
                let scaled = (f64::from(other.max(0)) * side.ratio_percent / 100.0).round();
                (scaled.min(f64::from(i32::MAX)) as i32).clamp(min, max)
            }
        }
    };
    cap.map_or(value, |cap| value.min(cap))
}
