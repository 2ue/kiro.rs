//! 账号被动质量状态与领域只读判断。

/// 账号被动质量采样状态。
///
/// 全部字段都来自真实用户请求，不做任何主动探测。该状态只在 Redis 中保存
/// 短窗口数据，实例重启或 Redis 清空后重新累积；调度器读取失败时必须退化为
/// 中性值，不得阻塞主请求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountQualityState {
    /// 失败率 EWMA，范围 `0.0..=1.0`。
    pub recent_error_rate: f64,
    /// 首字延迟 EWMA（毫秒）。仅流式请求有值。
    pub ttft_ewma_ms: Option<f64>,
    /// 总耗时 EWMA（毫秒）。
    pub latency_ewma_ms: Option<f64>,
    /// 累计样本数，用于 `quality_min_samples` 门槛判断。
    pub sample_count: u64,
    /// 临时避让到期时间（epoch 毫秒）。
    pub probation_until_ms: Option<i64>,
    /// 连续进入避让的次数，用于指数退避。
    pub probation_level: u32,
    /// 避让到期时间戳（epoch 毫秒），用于恢复爬坡线性衰减。
    pub probation_cleared_at_ms: Option<i64>,
    /// 当前劣化判定窗口内的样本数。
    ///
    /// 该窗口与质量样本 TTL 分离：TTL 决定调度评分数据保留多久，
    /// 窗口只用于判断“失败是否持续发生”，避免很久以前的失败在新一轮
    /// 请求到来时立即触发再次避让。
    pub degrade_window_sample_count: u64,
    /// 当前劣化判定窗口内的失败数。
    pub degrade_window_failure_count: u64,
    /// 当前劣化判定窗口起点（epoch 毫秒）。
    pub degrade_window_started_at_ms: Option<i64>,
}

impl AccountQualityState {
    /// 样本是否足够参与质量评分。
    pub fn has_enough_samples(&self, min_samples: u64) -> bool {
        self.sample_count >= min_samples.max(1)
    }

    /// 当前是否处于临时避让。
    pub fn is_in_probation(&self, now_ms: i64) -> bool {
        self.probation_until_ms
            .is_some_and(|until_ms| until_ms > now_ms)
    }

    /// 恢复爬坡进度：`0.0` 表示刚恢复，`1.0` 表示完全恢复。
    ///
    /// 避让到期后不立刻全量回流，避免高优先级池恢复后瞬间被打满。
    pub fn recovery_progress(&self, now_ms: i64, ramp_ms: i64) -> f64 {
        if ramp_ms <= 0 || self.is_in_probation(now_ms) {
            return 1.0;
        }
        match self.probation_cleared_at_ms {
            Some(cleared_at_ms) => {
                let elapsed = now_ms.saturating_sub(cleared_at_ms);
                if elapsed >= ramp_ms {
                    1.0
                } else {
                    (elapsed as f64 / ramp_ms as f64).clamp(0.0, 1.0)
                }
            }
            None => 1.0,
        }
    }
}
