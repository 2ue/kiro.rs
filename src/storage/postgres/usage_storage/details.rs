use super::*;
use crate::usage::{AccountAttempt, AccountBilling};
use sqlx::types::Json;

pub(in crate::storage::postgres) async fn write_details(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
    corrected: &[String],
) -> anyhow::Result<()> {
    // 仅清除成功更正的旧明细。新增和被清理水位拒绝的请求均不执行删除。
    if !corrected.is_empty() {
        sqlx::query(
            "WITH attempts AS (DELETE FROM usage_attempts WHERE request_id=ANY($1)),
                  billing AS (DELETE FROM usage_billing WHERE request_id=ANY($1)),
                  tokens AS (DELETE FROM usage_token_snapshots WHERE request_id=ANY($1)),
                  latency AS (DELETE FROM usage_latency_details WHERE request_id=ANY($1)),
                  errors AS (DELETE FROM usage_error_details WHERE request_id=ANY($1))
             DELETE FROM usage_artifacts WHERE request_id=ANY($1)",
        )
        .bind(corrected.to_vec())
        .execute(&mut **tx)
        .await?;
    }
    for batch in records.chunks(1000) {
        write_attempts(tx, batch).await?;
        write_billing(tx, batch).await?;
        write_snapshots(tx, batch).await?;
        write_latency(tx, batch).await?;
        write_errors(tx, batch).await?;
        write_artifacts(tx, batch).await?;
    }
    Ok(())
}

async fn write_attempts(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
) -> anyhow::Result<()> {
    let mut attempts: Vec<(&str, &AccountAttempt)> = Vec::new();
    for record in records {
        for attempt in &record.external_attempts {
            anyhow::ensure!(
                i32::try_from(attempt.attempt).is_ok() && i64::try_from(attempt.pool_id).is_ok(),
                "用量记录 {} 的尝试编号或账号超出范围",
                record.id
            );
            attempts.push((&record.id, attempt));
        }
    }
    for chunk in attempts.chunks(5000) {
        let mut query = QueryBuilder::new(
            "INSERT INTO usage_attempts
            (request_id, ordinal, target_id, target_name, outbound_model, status,
             action, duration_ms, error_type, error_message, raw_upstream_error) ",
        );
        query.push_values(chunk, |mut row, (id, attempt)| {
            row.push_bind(id)
                .push_bind(attempt.attempt as i32)
                .push_bind(attempt.pool_id as i64)
                .push_bind(&attempt.pool_name)
                .push_bind(&attempt.outbound_model)
                .push_bind(attempt.status.map(i32::from))
                .push_bind(&attempt.action)
                .push_bind(u64_to_i64(attempt.duration_ms))
                .push_bind(&attempt.error_type)
                .push_bind(&attempt.error_message)
                .push_bind(attempt.raw_upstream_error.as_ref().map(Json));
        });
        query.build().persistent(false).execute(&mut **tx).await?;
    }
    Ok(())
}

async fn write_billing(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
) -> anyhow::Result<()> {
    let billing: Vec<(&str, &AccountBilling)> = records
        .iter()
        .filter_map(|record| {
            record
                .account_billing
                .as_ref()
                .map(|bill| (record.id.as_str(), bill))
        })
        .collect();
    if billing.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::new(
        "INSERT INTO usage_billing
         (request_id, raw_cost_usd, shaped_cost_usd, uplifted_cost_usd, profit_usd,
          reported_cost_usd, billable_cost_usd, cost_floor_delta_usd, cost_floor_applied,
          pricing_available, pricing_model, raw_usage_source, usage_projection_mode,
          usage_projection_applied, usage_estimated, usage_estimate_reason, request_input_tokens,
          stream_response_mode, usage_candidate_path, body_usage_projection_applied,
          raw_cost_present, reported_cost_present) ",
    );
    query.push_values(&billing, |mut row, (id, bill)| {
        row.push_bind(id)
            .push_bind(bill.raw_cost_usd)
            .push_bind(bill.shaped_cost_usd)
            .push_bind(bill.uplifted_cost_usd)
            .push_bind(bill.profit_usd)
            .push_bind(bill.reported_cost_usd)
            .push_bind(bill.billable_cost_usd)
            .push_bind(bill.cost_floor_delta_usd)
            .push_bind(bill.cost_floor_applied)
            .push_bind(bill.pricing_available)
            .push_bind(bill.pricing_model.clone())
            .push_bind(bill.raw_usage_source.as_str())
            .push_bind(bill.usage_projection_mode.clone())
            .push_bind(bill.usage_projection_applied)
            .push_bind(bill.usage_estimated)
            .push_bind(bill.usage_estimate_reason.clone())
            .push_bind(bill.request_input_tokens)
            .push_bind(bill.stream_response_mode.clone())
            .push_bind(bill.usage_candidate_path.clone())
            .push_bind(bill.body_usage_projection_applied)
            .push_bind(bill.raw_cost_present)
            .push_bind(bill.reported_cost_present);
    });
    query.build().persistent(false).execute(&mut **tx).await?;
    Ok(())
}

async fn write_snapshots(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
) -> anyhow::Result<()> {
    let mut snapshots: Vec<(String, &'static str, AccountUsageSnapshot)> = Vec::new();
    for record in records {
        if let Some(raw) = &record.raw_usage {
            snapshots.push((record.id.clone(), "rawUsage", *raw));
        }
        if let Some(bill) = record.account_billing.as_ref() {
            snapshots.push((record.id.clone(), "accountBilling.rawUsage", bill.raw_usage));
            if bill.raw_cost_usage_present {
                snapshots.push((
                    record.id.clone(),
                    "accountBilling.rawCostUsage",
                    bill.raw_cost_usage,
                ));
            }
            snapshots.extend([
                (
                    record.id.clone(),
                    "accountBilling.shapedUsage",
                    bill.shaped_usage,
                ),
                (
                    record.id.clone(),
                    "accountBilling.reportedUsage",
                    bill.reported_usage,
                ),
            ]);
        }
    }
    if snapshots.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::new(
        "INSERT INTO usage_token_snapshots
         (request_id, basis, total_input_tokens, input_tokens, billable_input_tokens,
          output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
          cache_creation_5m_input_tokens, cache_creation_1h_input_tokens) ",
    );
    query.push_values(&snapshots, |mut row, (id, basis, usage)| {
        row.push_bind(id)
            .push_bind(basis)
            .push_bind(usage.total_input_tokens)
            .push_bind(usage.input_tokens)
            .push_bind(usage.billable_input_tokens)
            .push_bind(usage.output_tokens)
            .push_bind(usage.cache_read_input_tokens)
            .push_bind(usage.cache_creation_input_tokens)
            .push_bind(usage.cache_creation_5m_input_tokens)
            .push_bind(usage.cache_creation_1h_input_tokens);
    });
    query.build().persistent(false).execute(&mut **tx).await?;
    Ok(())
}

async fn write_latency(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
) -> anyhow::Result<()> {
    let mut traces = Vec::new();
    for record in records {
        if let Some(trace) = &record.latency_trace {
            let reason = trace
                .terminal_reason
                .map(serde_json::to_value)
                .transpose()?;
            traces.push((record.id.clone(), trace.clone(), reason));
        }
    }
    if traces.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::new(
        "INSERT INTO usage_latency_details
         (request_id, upstream_header_ms, downstream_first_byte_ms, first_upstream_chunk_ms,
          first_output_delta_ms, first_thinking_delta_ms, first_visible_text_delta_ms,
          stream_retry_attempts, terminal_reason, upstream_message_status, trace) ",
    );
    query.push_values(&traces, |mut row, (id, trace, reason)| {
        row.push_bind(id)
            .push_bind(u64_to_i64_opt(trace.upstream_header_ms))
            .push_bind(u64_to_i64_opt(trace.downstream_first_byte_ms))
            .push_bind(u64_to_i64_opt(trace.first_upstream_chunk_ms))
            .push_bind(u64_to_i64_opt(trace.first_output_delta_ms))
            .push_bind(u64_to_i64_opt(trace.first_thinking_delta_ms))
            .push_bind(u64_to_i64_opt(trace.first_visible_text_delta_ms))
            .push_bind(trace.stream_retry_attempts.map(i64::from))
            .push_bind(reason.as_ref().and_then(serde_json::Value::as_str))
            .push_bind(&trace.upstream_message_status)
            .push_bind(Json(trace));
    });
    query.build().persistent(false).execute(&mut **tx).await?;
    Ok(())
}

async fn write_errors(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
) -> anyhow::Result<()> {
    let errors: Vec<&UsageRecord> = records
        .iter()
        .filter(|record| {
            record.raw_upstream_error.is_some()
                || record.error_metadata.is_some()
                || record.public_error_type.is_some()
                || record.public_error_message.is_some()
                || record.public_error_status_code.is_some()
        })
        .collect();
    if errors.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::new(
        "INSERT INTO usage_error_details
         (request_id, public_error_type, public_error_message, public_error_status_code,
          raw_upstream_error, metadata) ",
    );
    query.push_values(&errors, |mut row, record| {
        row.push_bind(&record.id)
            .push_bind(record.public_error_type.clone())
            .push_bind(record.public_error_message.clone())
            .push_bind(record.public_error_status_code.map(i32::from))
            .push_bind(record.raw_upstream_error.as_ref().map(Json))
            .push_bind(record.error_metadata.clone());
    });
    query.build().persistent(false).execute(&mut **tx).await?;
    Ok(())
}

async fn write_artifacts(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
) -> anyhow::Result<()> {
    let mut artifacts: Vec<(String, &'static str, Option<String>, String)> = Vec::new();
    for record in records {
        let source = record
            .account_billing
            .as_ref()
            .map(|bill| bill.raw_usage_source.as_str().to_owned());
        for (kind, source, value) in [
            ("raw_upstream_usage", source, &record.raw_upstream_usage),
            ("payload_breakdown", None, &record.payload_breakdown),
            ("payload_guard_report", None, &record.payload_guard_report),
        ] {
            if let Some(value) = value {
                let payload = serde_json::to_string(value)?;
                artifacts.push((record.id.clone(), kind, source.clone(), payload));
            }
        }
    }
    if artifacts.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::new(
        "INSERT INTO usage_artifacts
         (request_id, kind, ordinal, source, format_version, size_bytes, payload_json) ",
    );
    query.push_values(&artifacts, |mut row, (id, kind, source, payload)| {
        row.push_bind(id)
            .push_bind(kind)
            .push("0")
            .push_bind(source)
            .push("'1'")
            .push_bind(payload.len() as i64)
            .push_bind(payload)
            .push_unseparated("::jsonb");
    });
    query.build().persistent(false).execute(&mut **tx).await?;
    Ok(())
}
