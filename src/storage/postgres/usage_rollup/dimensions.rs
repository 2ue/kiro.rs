use super::*;

/// 一条记录里每次账号尝试各自的汇总增量：每个尝试贡献一次 `requests`，
/// `action == "success"` 计成功、否则计错误；耗时取尝试自己的耗时，token/成本列为 0。
/// 最终成功的那次尝试也在内，所以 `account_attempt.requests >= account.requests`。
pub(in crate::storage::postgres) fn usage_rollup_attempt_entries(
    record: &UsageRecord,
    direction: i64,
) -> Vec<(UsageRollupDimension, UsageRollupMetrics)> {
    let sign = if direction < 0 { -1 } else { 1 };
    let last_index = record.external_attempts.len().saturating_sub(1);
    let earlier_duration_ms: u64 = record
        .external_attempts
        .iter()
        .take(last_index)
        .map(|attempt| attempt.duration_ms)
        .sum();
    record
        .external_attempts
        .iter()
        .enumerate()
        .map(|(index, attempt)| {
            // 拿到响应头时最后一次尝试就记成了 success；之后流中途出错或客户端断开，
            // 记录状态不再是 Success，这次尝试也要按失败计，和账号维度同一口径。
            // 它的耗时取整个请求耗时减去前面几次尝试，而不是只到响应头。
            let dispatched = index == last_index && attempt.action == "success";
            let success = if dispatched {
                record.status == UsageRecordStatus::Success
            } else {
                attempt.action == "success"
            };
            let duration_ms = if dispatched {
                record
                    .duration_ms
                    .saturating_sub(earlier_duration_ms)
                    .max(attempt.duration_ms)
            } else {
                attempt.duration_ms
            };
            let duration = duration_ms.min(i64::MAX as u64) as i64;
            let metrics = UsageRollupMetrics {
                requests: sign,
                success_requests: signed_bool(success, sign),
                error_requests: signed_bool(!success, sign),
                duration_ms_sum: duration * sign,
                duration_ms_count: sign,
                duration_ms_max: if sign > 0 { duration } else { 0 },
                ..UsageRollupMetrics::default()
            };
            let dimension = UsageRollupDimension {
                dimension: USAGE_ROLLUP_ACCOUNT_ATTEMPT_DIMENSION,
                key: attempt.pool_id.to_string(),
                label: Some(attempt.pool_name.trim())
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                include_time_bucket: true,
            };
            (dimension, metrics)
        })
        .collect()
}

pub(super) fn usage_rollup_dimensions(record: &UsageRecord) -> Vec<UsageRollupDimension> {
    usage_rollup_dimensions_with_platform(record, true)
}

pub(super) fn usage_rollup_dimensions_with_platform(
    record: &UsageRecord,
    include_platform: bool,
) -> Vec<UsageRollupDimension> {
    let status = usage_status_value(record.status).to_string();
    let source = usage_source_value(record.usage_source).to_string();
    let model = non_empty_or_unknown(&record.model);
    let endpoint = non_empty_or_unknown(&record.endpoint);
    let mut dimensions = vec![
        UsageRollupDimension {
            dimension: "global",
            key: "all".to_string(),
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "status",
            key: status,
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "usage_source",
            key: source,
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "model",
            key: model,
            label: None,
            include_time_bucket: true,
        },
        UsageRollupDimension {
            dimension: "endpoint",
            key: endpoint,
            label: None,
            include_time_bucket: true,
        },
    ];

    if include_platform {
        dimensions.push(UsageRollupDimension {
            dimension: "platform",
            key: record.platform.as_str().to_string(),
            label: None,
            include_time_bucket: true,
        });
    }

    let request_api_key = non_empty_or_unknown(record.request_api_key_id.as_deref().unwrap_or(""));
    dimensions.push(UsageRollupDimension {
        dimension: "request_api_key",
        key: request_api_key,
        label: None,
        include_time_bucket: true,
    });

    if let Some(credential_id) = record.credential_id {
        dimensions.push(UsageRollupDimension {
            dimension: "credential",
            key: credential_id.to_string(),
            label: record
                .credential_label
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            include_time_bucket: true,
        });
    }

    if let Some(account_id) = record.account_id {
        dimensions.push(UsageRollupDimension {
            dimension: "account",
            key: account_id.to_string(),
            label: record
                .account_name
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            include_time_bucket: true,
        });
    }

    if let Some(conversation_id) = record
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        dimensions.push(UsageRollupDimension {
            dimension: "conversation",
            key: conversation_id.to_string(),
            label: None,
            include_time_bucket: false,
        });
    }

    if record.status != UsageRecordStatus::Success {
        dimensions.push(UsageRollupDimension {
            dimension: "error",
            key: record
                .error_type
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(usage_status_value(record.status))
                .to_string(),
            label: record
                .error_message
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            include_time_bucket: true,
        });
        // 准入拒绝（限额、并发等）单独按请求密钥计数，安全页用它显示“24h 拒绝 N 次”。
        if record.error_type.as_deref() == Some(USAGE_REQUEST_REJECTION_ERROR_TYPE)
            && let Some(key_id) = record
                .request_api_key_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        {
            dimensions.push(UsageRollupDimension {
                dimension: USAGE_ROLLUP_REQUEST_KEY_REJECTION_DIMENSION,
                key: key_id.to_string(),
                label: None,
                include_time_bucket: true,
            });
        }
    }

    dimensions
}
