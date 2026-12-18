use super::*;
pub(in crate::storage::postgres) fn usage_record_from_structured_row(
    row: &PgRow,
) -> anyhow::Result<UsageRecord> {
    let mut record = decode_row(row)?;
    super::usage_write::apply_usage_record_legacy_cost_compatibility(&mut record);
    Ok(record)
}

pub(super) fn decode_row(row: &PgRow) -> anyhow::Result<UsageRecord> {
    let platform: String = row.try_get("platform")?;
    let status_text: String = row.try_get("status")?;
    let source_text: String = row.try_get("usage_source")?;
    let route_kind: Option<String> = row.try_get("route_kind")?;
    let route_subtype: Option<String> = row.try_get("route_subtype")?;
    let attempts: serde_json::Value = row.try_get("attempts")?;
    let billing: Option<serde_json::Value> = row.try_get("billing")?;
    let raw_usage: Option<serde_json::Value> = row.try_get("raw_usage")?;
    let error_details: Option<serde_json::Value> = row.try_get("error_details")?;
    let payload_breakdown: Option<serde_json::Value> = row.try_get("payload_breakdown")?;
    let payload_guard_report: Option<serde_json::Value> = row.try_get("payload_guard_report")?;
    let latency_trace: Option<serde_json::Value> = row.try_get("latency_trace")?;
    let record = UsageRecord {
        platform: serde_json::from_value(platform.into())?,
        account_cost_usd: row.try_get("account_cost_usd")?,
        id: row.try_get("id")?,
        created_at: row.try_get::<DateTime<Utc>, _>("created_at")?.to_rfc3339(),
        endpoint: row.try_get("endpoint")?,
        stream: row.try_get("stream")?,
        model: row.try_get("model")?,
        route_id: row.try_get::<Option<i64>, _>("route_id")?.map(|v| v as u64),
        config_generation: row
            .try_get::<Option<i64>, _>("config_generation")?
            .map(|v| v as u64),
        requested_max_tokens: row.try_get("requested_max_tokens")?,
        downstream_stop_reason: row.try_get("downstream_stop_reason")?,
        upstream_model: row.try_get("upstream_model")?,
        external_outbound_model: row.try_get("external_outbound_model")?,
        upstream_response_model: row.try_get("upstream_response_model")?,
        model_resolution_source: row.try_get("model_resolution_source")?,
        model_resolution_note: row.try_get("model_resolution_note")?,
        conversation_id: row.try_get("conversation_id")?,
        request_api_key_id: row.try_get("request_api_key_id")?,
        credential_id: row
            .try_get::<Option<i64>, _>("credential_id")?
            .map(|v| v as u64),
        credential_label: row.try_get("credential_label")?,
        status: UsageRecordStatus::parse(&status_text)
            .ok_or_else(|| anyhow::anyhow!("unknown usage status {status_text}"))?,
        usage_source: UsageSource::parse(&source_text)
            .ok_or_else(|| anyhow::anyhow!("unknown usage source {source_text}"))?,
        raw_usage: raw_usage.map(serde_json::from_value).transpose()?,
        raw_upstream_usage: row.try_get("raw_upstream_usage")?,
        total_input_tokens: row.try_get("total_input_tokens")?,
        compat_input_tokens: row.try_get("compat_input_tokens")?,
        billable_input_tokens: row.try_get("billable_input_tokens")?,
        output_tokens: row.try_get("output_tokens")?,
        cache_read_input_tokens: row.try_get("cache_read_input_tokens")?,
        cache_creation_input_tokens: row.try_get("cache_creation_input_tokens")?,
        cache_creation_5m_input_tokens: row.try_get("cache_creation_5m_input_tokens")?,
        cache_creation_1h_input_tokens: row.try_get("cache_creation_1h_input_tokens")?,
        estimated_cost_usd: row.try_get("estimated_cost_usd")?,
        original_cost_usd: row.try_get("original_cost_usd")?,
        pricing_available: row.try_get("pricing_available")?,
        pricing_model: row.try_get("pricing_model")?,
        duration_ms: row.try_get::<i64, _>("duration_ms")?.max(0) as u64,
        first_token_latency_ms: row
            .try_get::<Option<i64>, _>("first_token_latency_ms")?
            .map(|v| v.max(0) as u64),
        response_latency_ms: row
            .try_get::<Option<i64>, _>("response_latency_ms")?
            .map(|v| v.max(0) as u64),
        latency_trace: latency_trace.map(serde_json::from_value).transpose()?,
        simulated: row.try_get("simulated")?,
        route_kind: route_kind
            .as_deref()
            .and_then(|value| (value == "account").then_some(UsageRouteKind::Account)),
        route_subtype: route_subtype
            .as_deref()
            .and_then(|value| (value == "account").then_some(UsageRouteSubtype::Account)),
        account_id: row
            .try_get::<Option<i64>, _>("target_id")?
            .map(|v| v as u64),
        account_name: row.try_get("target_name")?,
        external_attempts: serde_json::from_value(attempts)?,
        usage_projection_applied: row.try_get("usage_projection_applied")?,
        account_billing: billing.map(serde_json::from_value).transpose()?,
        error_type: row.try_get("error_type")?,
        error_message: row.try_get("error_message")?,
        error_detail: row.try_get("error_detail")?,
        error_status_code: row
            .try_get::<Option<i32>, _>("error_status_code")?
            .map(|v| v.clamp(0, u16::MAX as i32) as u16),
        error_source: row.try_get("error_source")?,
        error_id: row.try_get("error_id")?,
        error_metadata: error_details
            .as_ref()
            .and_then(|v| v.get("metadata"))
            .filter(|v| !v.is_null())
            .cloned(),
        raw_upstream_error: error_details
            .as_ref()
            .and_then(|v| v.get("rawUpstreamError"))
            .filter(|value| !value.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()?,
        public_error_status_code: error_details
            .as_ref()
            .and_then(|v| v.get("publicErrorStatusCode"))
            .and_then(serde_json::Value::as_u64)
            .map(|v| v.min(u16::MAX as u64) as u16),
        public_error_type: error_details
            .as_ref()
            .and_then(|v| v.get("publicErrorType"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        public_error_message: error_details
            .as_ref()
            .and_then(|v| v.get("publicErrorMessage"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        payload_breakdown,
        payload_guard_report,
    };
    Ok(record)
}
