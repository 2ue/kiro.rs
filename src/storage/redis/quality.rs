use super::*;
use std::sync::LazyLock;

const ACCOUNT_QUALITY_FIELDS: [&str; 10] = [
    "recent_error_rate",
    "ttft_ewma_ms",
    "latency_ewma_ms",
    "sample_count",
    "probation_until_ms",
    "probation_level",
    "probation_cleared_at_ms",
    "degrade_window_sample_count",
    "degrade_window_failure_count",
    "degrade_window_started_at_ms",
];

fn script(body: &str) -> redis::Script {
    let source = format!(
        "local fields = {{'{}'}}\n{}\n{}",
        ACCOUNT_QUALITY_FIELDS.join("','"),
        include_str!("lua/quality_read.lua"),
        body
    );
    redis::Script::new(&source)
}

pub(super) static SNAPSHOT: LazyLock<redis::Script> =
    LazyLock::new(|| script(include_str!("lua/coordinator_snapshot.lua")));
static SAMPLE: LazyLock<redis::Script> =
    LazyLock::new(|| script(include_str!("lua/quality_sample.lua")));
static PROBATION: LazyLock<redis::Script> =
    LazyLock::new(|| script(include_str!("lua/quality_probation.lua")));

impl RedisStore {
    /// 记录质量样本，并维护独立的劣化判定窗口。
    ///
    /// 保留不带窗口参数的 `record_account_quality_sample` 作为兼容入口，
    /// 让现有诊断/测试调用仍保持原有语义；调度主路径传入配置的窗口时长。
    pub async fn record_account_quality_sample_with_window(
        &self,
        pool_id: u64,
        success: bool,
        ttft_ms: Option<u64>,
        latency_ms: Option<u64>,
        tuning: AccountQualitySampleTuning,
    ) -> anyhow::Result<AccountQualityState> {
        let AccountQualitySampleTuning {
            alpha,
            ttl,
            degrade_window,
        } = tuning;

        // Quality sampling is deliberately isolated from the scheduler capacity
        // connection. A burst of detached EWMA writes must not queue behind
        // lease/snapshot commands on the dispatch hot path.
        let mut manager = self.quality_sample_manager();
        let values: Vec<Option<String>> = SAMPLE
            .key(self.key(account_quality_key(pool_id)))
            .arg(i64::from(success))
            .arg(ttft_ms.map(|value| value as i64).unwrap_or(-1))
            .arg(latency_ms.map(|value| value as i64).unwrap_or(-1))
            .arg(alpha.clamp(0.01, 1.0))
            .arg(ttl.as_millis().max(1) as i64)
            .arg(degrade_window.as_millis() as i64)
            .invoke_async(&mut manager)
            .await?;
        Ok(decode_account_quality_fields(&values).unwrap_or_default())
    }

    /// 写入账号临时避让状态，并在已完成恢复爬坡时显式重置退避层级。
    pub async fn mark_account_probation_with_reset(
        &self,
        pool_id: u64,
        probation_until_ms: i64,
        probation_level: u32,
        ttl: StdDuration,
        reset_level: bool,
    ) -> anyhow::Result<()> {
        let mut manager = self.quality_sample_manager();
        let _: i64 = PROBATION
            .key(self.key(account_quality_key(pool_id)))
            .arg(probation_until_ms)
            .arg(i64::from(probation_level))
            .arg(ttl.as_millis().max(1) as i64)
            .arg(i64::from(reset_level))
            .invoke_async(&mut manager)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
/// 解析旧 Redis JSON 格式的质量状态。
///
/// 任何解析失败都返回 `None`，由调用方退化为中性值——质量数据是调度优化项，
/// 不是可用性依赖项，绝不能因为它的损坏而影响主请求。
pub(super) fn decode_account_quality_state(raw: &str) -> Option<AccountQualityState> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    let values = ACCOUNT_QUALITY_FIELDS
        .iter()
        .map(|field| {
            object
                .get(*field)
                .and_then(serde_json::Value::as_f64)
                .map(|value| value.to_string())
        })
        .collect::<Vec<_>>();
    decode_account_quality_fields(&values)
}

pub(super) fn decode_account_quality_fields(
    values: &[Option<String>],
) -> Option<AccountQualityState> {
    decode_quality_numbers(|index| values.get(index)?.as_ref()?.parse::<f64>().ok())
}

pub(super) fn decode_account_quality_value(value: &redis::Value) -> Option<AccountQualityState> {
    let redis::Value::Array(fields) = value else {
        return None;
    };
    let mut valid = false;
    let state = decode_quality_numbers(|index| {
        let number = match fields.get(index)? {
            redis::Value::BulkString(raw) => std::str::from_utf8(raw).ok()?.parse().ok(),
            redis::Value::Int(value) => Some(*value as f64),
            redis::Value::Double(value) => Some(*value),
            _ => None,
        };
        valid |= number.is_some();
        number
    });
    valid.then_some(state).flatten()
}

fn decode_quality_numbers(
    mut read_f64: impl FnMut(usize) -> Option<f64>,
) -> Option<AccountQualityState> {
    Some(AccountQualityState {
        recent_error_rate: read_f64(0)
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0),
        ttft_ewma_ms: read_f64(1).filter(|value| value.is_finite() && *value >= 0.0),
        latency_ewma_ms: read_f64(2).filter(|value| value.is_finite() && *value >= 0.0),
        sample_count: read_f64(3)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        probation_until_ms: read_f64(4)
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
        probation_level: read_f64(5)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u32,
        probation_cleared_at_ms: read_f64(6)
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
        degrade_window_sample_count: read_f64(7)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        degrade_window_failure_count: read_f64(8)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        degrade_window_started_at_ms: read_f64(9)
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
    })
}
