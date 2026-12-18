//! 将可筛选字段拆成 Redis Hash 字段，供应商原文和稀疏诊断按字段单独编码。
use super::super::USAGE_RECORDS_INDEX_KEY;
use crate::common::contracts::platform::Platform;
use crate::usage::UsageRecord;
use anyhow::Context;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;

const SNAPSHOT_DIAGNOSTICS_MAX_BYTES: usize = 128 * 1024;
const SNAPSHOT_ATTEMPTS_MAX: usize = 128;

pub(crate) fn platform_index(platform: Platform) -> String {
    format!("{USAGE_RECORDS_INDEX_KEY}:platform:{}", platform.as_str())
}

pub(crate) fn encode_snapshot(record: &UsageRecord) -> anyhow::Result<Vec<(String, String)>> {
    let value = serde_json::to_value(record)?;
    let object = value.as_object().context("用量快照必须为对象")?;
    let mut fields = BTreeMap::new();
    let mut diagnostics_bytes = 0usize;
    for (key, value) in object {
        if key == "externalAttempts" {
            let attempts = value.as_array().context("externalAttempts 必须为数组")?;
            if attempts.len() > SNAPSHOT_ATTEMPTS_MAX {
                fields.insert("incomplete".to_string(), "b:true".to_string());
                fields.insert("attemptCount".to_string(), "n:0".to_string());
                continue;
            }
            fields.insert("attemptCount".to_string(), format!("n:{}", attempts.len()));
            for (index, attempt) in attempts.iter().enumerate() {
                let attempt = attempt.as_object().context("attempt 必须为对象")?;
                for (name, value) in attempt {
                    let key = format!("attempt:{index}:{name}");
                    if is_diagnostic_field(name) {
                        diagnostics_bytes =
                            add_diagnostic(&mut fields, &key, value, diagnostics_bytes)?;
                    } else {
                        fields.insert(key, encode_value(value)?);
                    }
                }
            }
            continue;
        }
        if is_diagnostic_field(key) {
            diagnostics_bytes = add_diagnostic(&mut fields, key, value, diagnostics_bytes)?;
            continue;
        }
        if let Some(nested) = value.as_object() {
            if matches!(key.as_str(), "rawUsage" | "accountBilling") {
                for (name, value) in nested {
                    if let Some(deep) = value.as_object() {
                        for (child, value) in deep {
                            fields.insert(format!("{key}:{name}:{child}"), encode_value(value)?);
                        }
                    } else {
                        fields.insert(format!("{key}:{name}"), encode_value(value)?);
                    }
                }
            } else {
                fields.insert(key.clone(), format!("j:{}", serde_json::to_string(value)?));
            }
        } else {
            fields.insert(key.clone(), encode_value(value)?);
        }
    }
    if let Some(billing) = record.account_billing.as_ref() {
        fields.insert(
            "accountBilling:rawCostPresent".to_owned(),
            format!("b:{}", billing.raw_cost_present),
        );
        fields.insert(
            "accountBilling:reportedCostPresent".to_owned(),
            format!("b:{}", billing.reported_cost_present),
        );
        fields.insert(
            "accountBilling:rawCostUsagePresent".to_owned(),
            format!("b:{}", billing.raw_cost_usage_present),
        );
    }
    if diagnostics_bytes > SNAPSHOT_DIAGNOSTICS_MAX_BYTES {
        fields.retain(|key, _| !is_diagnostic_field(key));
        fields.insert("incomplete".to_string(), "b:true".to_string());
    }
    Ok(fields.into_iter().collect())
}

fn is_diagnostic_field(field: &str) -> bool {
    matches!(
        field,
        "rawUpstreamUsage"
            | "latencyTrace"
            | "errorMetadata"
            | "rawUpstreamError"
            | "payloadBreakdown"
            | "payloadGuardReport"
            | "errorMessage"
            | "errorDetail"
            | "publicErrorMessage"
            | "modelResolutionNote"
    ) || field.ends_with(":rawUpstreamError")
        || field.ends_with(":errorMessage")
}

fn add_diagnostic(
    fields: &mut BTreeMap<String, String>,
    key: &str,
    value: &Value,
    total_bytes: usize,
) -> anyhow::Result<usize> {
    let encoded = encode_value(value)?;
    let bytes = total_bytes
        .saturating_add(key.len())
        .saturating_add(encoded.len());
    if bytes <= SNAPSHOT_DIAGNOSTICS_MAX_BYTES {
        fields.insert(key.to_owned(), encoded);
    }
    Ok(bytes)
}

fn encode_value(value: &Value) -> anyhow::Result<String> {
    Ok(match value {
        Value::Null => "z:".to_owned(),
        Value::Bool(value) => format!("b:{value}"),
        Value::Number(value) => format!("n:{value}"),
        Value::String(value) => format!("s:{value}"),
        Value::Array(_) | Value::Object(_) => format!("j:{}", serde_json::to_string(value)?),
    })
}

pub(crate) fn decode_snapshot(fields: HashMap<String, String>) -> anyhow::Result<UsageRecord> {
    let mut root = serde_json::Map::new();
    let mut nested: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    let mut attempts: BTreeMap<usize, serde_json::Map<String, Value>> = BTreeMap::new();
    let mut has_attempt_count = false;
    for (key, value) in fields {
        // 内部 CAS 指纹只参与并发删除校验，不属于 UsageRecord 领域字段。
        if key == "__fingerprint" {
            continue;
        }
        if let Some(rest) = key.strip_prefix("attempt:") {
            let (index, name) = rest.split_once(':').context("attempt 字段键无效")?;
            let index: usize = index.parse().context("attempt 序号无效")?;
            let value = decode_value(&value)?;
            attempts
                .entry(index)
                .or_default()
                .insert(name.to_owned(), value);
        } else if let Some(rest) = key.strip_prefix("rawUsage:") {
            let (name, child) = rest
                .split_once(':')
                .map_or((rest, None), |(a, b)| (a, Some(b)));
            if let Some(child) = child {
                nested
                    .entry("rawUsage".into())
                    .or_default()
                    .entry(name.to_owned())
                    .or_insert_with(|| Value::Object(serde_json::Map::new()))
                    .as_object_mut()
                    .context("rawUsage 子字段无效")?
                    .insert(child.to_owned(), decode_value(&value)?);
            } else {
                nested
                    .entry("rawUsage".into())
                    .or_default()
                    .insert(name.to_owned(), decode_value(&value)?);
            }
        } else if let Some(rest) = key.strip_prefix("accountBilling:") {
            let (name, child) = rest
                .split_once(':')
                .map_or((rest, None), |(a, b)| (a, Some(b)));
            if let Some(child) = child {
                nested
                    .entry("accountBilling".into())
                    .or_default()
                    .entry(name.to_owned())
                    .or_insert_with(|| Value::Object(serde_json::Map::new()))
                    .as_object_mut()
                    .context("accountBilling 子字段无效")?
                    .insert(child.to_owned(), decode_value(&value)?);
            } else {
                nested
                    .entry("accountBilling".into())
                    .or_default()
                    .insert(name.to_owned(), decode_value(&value)?);
            }
        } else if key == "attemptCount" {
            has_attempt_count = true;
        } else if key == "incomplete" {
            continue;
        } else {
            root.insert(key, decode_value(&value)?);
        }
    }
    for (key, value) in nested {
        root.insert(key, Value::Object(value));
    }
    if root.contains_key("externalAttempts") || !attempts.is_empty() || has_attempt_count {
        root.insert(
            "externalAttempts".to_owned(),
            Value::Array(attempts.into_values().map(Value::Object).collect()),
        );
    }
    // Older snapshots omitted platform. Read them using the original default.
    if !root.contains_key("platform") {
        root.insert("platform".into(), Value::String("claude".into()));
    }
    Ok(serde_json::from_value(Value::Object(root))?)
}

fn decode_value(value: &str) -> anyhow::Result<Value> {
    let (kind, raw) = value.split_once(':').context("Redis Hash 值缺少类型标记")?;
    Ok(match kind {
        "s" => Value::String(raw.to_owned()),
        "n" => Value::Number(serde_json::Number::from_str(raw).context("Redis 数值字段无效")?),
        "b" => Value::Bool(raw.parse().context("Redis 布尔字段无效")?),
        "z" => Value::Null,
        "j" => serde_json::from_str(raw).context("Redis JSON 明细无效")?,
        _ => anyhow::bail!("未知 Redis Hash 字段类型"),
    })
}
