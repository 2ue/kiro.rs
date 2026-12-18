use super::*;
pub(in crate::storage::postgres) async fn load_rollup_records(
    tx: &mut Transaction<'_, Postgres>,
    platform: Option<Platform>,
    last_id: Option<&str>,
) -> anyhow::Result<Vec<(String, UsageRecord, bool, i64)>> {
    let mut query = sqlx::QueryBuilder::<Postgres>::new(rollup_select());
    query.push(" WHERE r.rollup_active AND r.structured_version > 0");
    if platform.is_some() {
        query
            .push(" AND r.platform = ")
            .push_bind(platform.unwrap().as_str());
    }
    query
        .push(" AND (")
        .push_bind(last_id)
        .push("::text IS NULL OR r.id > ")
        .push_bind(last_id)
        .push(") ORDER BY r.id LIMIT 500");
    let rows = query.build().fetch_all(&mut **tx).await?;
    rows.into_iter()
        .map(|row| {
            let include_platform: bool = row.try_get("legacy_platform_present")?;
            let generation: i64 = row.try_get("platform_rollup_generation")?;
            let record = super::record::decode_row(&row)?;
            let id = record.id.clone();
            Ok((id, record, include_platform, generation))
        })
        .collect()
}

pub(in crate::storage::postgres) async fn require_structured_rollup_records(
    tx: &mut Transaction<'_, Postgres>,
    platform: Option<Platform>,
) -> anyhow::Result<()> {
    let pending = if let Some(platform) = platform {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM usage_records WHERE rollup_active
             AND structured_version=0 AND platform=$1)",
        )
        .bind(platform.as_str())
        .fetch_one(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM usage_records WHERE rollup_active
             AND structured_version=0)",
        )
        .fetch_one(&mut **tx)
        .await?
    };
    if pending {
        anyhow::bail!(
            "汇总重建遇到未结构化的活跃用量记录，请先运行 PostgreSQL 用量结构化回填维护任务"
        );
    }
    Ok(())
}

pub(in crate::storage::postgres) async fn load_usage_records_by_ids(
    tx: &mut Transaction<'_, Postgres>,
    ids: Vec<String>,
) -> anyhow::Result<Vec<(UsageRecord, bool, i64)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(&format!(
        "{} WHERE r.id = ANY($1) AND r.structured_version > 0 ORDER BY r.id",
        rollup_select()
    ))
    .bind(ids.clone())
    .fetch_all(&mut **tx)
    .await?;
    anyhow::ensure!(
        rows.len() == ids.len(),
        "清理遇到未结构化的汇总活动用量记录，请先运行 PostgreSQL 用量结构化回填维护任务"
    );
    rows.into_iter()
        .map(|row| {
            let include_platform = row.try_get("legacy_platform_present")?;
            let generation = row.try_get("platform_rollup_generation")?;
            Ok((
                super::record::decode_row(&row)?,
                include_platform,
                generation,
            ))
        })
        .collect()
}

// Rebuilds, corrections and cleanup never hydrate diagnostic artifacts or response traces.
fn rollup_select() -> &'static str {
    r#"
    SELECT r.id, r.platform, r.created_at, r.endpoint, r.stream, r.model, r.conversation_id,
        r.status, r.usage_source, r.total_input_tokens, r.compat_input_tokens,
        r.billable_input_tokens, r.output_tokens, r.cache_read_input_tokens,
        r.cache_creation_input_tokens, r.cache_creation_5m_input_tokens, r.cache_creation_1h_input_tokens,
        r.estimated_cost_usd, r.original_cost_usd, r.account_cost_usd, r.pricing_available,
        r.duration_ms, r.simulated, r.error_type, r.request_api_key_id,
        CASE WHEN r.status <> 'success' THEN r.error_message END AS error_message,
        r.credential_id, r.credential_label, r.target_id, r.target_name, r.route_kind,
        r.legacy_platform_present, r.platform_rollup_generation,
        COALESCE((SELECT jsonb_agg(jsonb_build_object(
            'attempt', a.ordinal, 'poolId', a.target_id, 'poolName', a.target_name,
            'action', a.action, 'durationMs', a.duration_ms
        ) ORDER BY a.ordinal) FROM usage_attempts a WHERE a.request_id=r.id), '[]'::jsonb) AS attempts,
        (SELECT jsonb_build_object(
            'rawCostUsd', b.raw_cost_usd, 'shapedCostUsd', b.shaped_cost_usd,
            'upliftedCostUsd', b.uplifted_cost_usd, 'reportedCostUsd', b.reported_cost_usd,
            'billableCostUsd', b.billable_cost_usd, 'costFloorDeltaUsd', b.cost_floor_delta_usd,
            'costFloorApplied', b.cost_floor_applied, 'pricingAvailable', b.pricing_available,
            'usageProjectionMode', b.usage_projection_mode, 'reportedUsage', '{}'::jsonb,
            'rawUsage', jsonb_build_object('totalInputTokens', s.total_input_tokens, 'outputTokens', s.output_tokens)
        ) FROM usage_billing b JOIN usage_token_snapshots s
            ON s.request_id=b.request_id AND s.basis='accountBilling.rawUsage'
            WHERE b.request_id=r.id) AS billing,
        (SELECT jsonb_build_object('totalInputTokens',s.total_input_tokens,'outputTokens',s.output_tokens)
            FROM usage_token_snapshots s WHERE s.request_id=r.id AND s.basis='rawUsage') AS raw_usage,
        NULL::bigint AS route_id, NULL::bigint AS config_generation, NULL::integer AS requested_max_tokens,
        NULL::text AS downstream_stop_reason, NULL::text AS pricing_model, NULL::text AS error_detail,
        NULL::text AS route_subtype, NULL::text AS upstream_model, NULL::text AS external_outbound_model,
        NULL::text AS upstream_response_model, NULL::text AS model_resolution_source, NULL::text AS model_resolution_note,
        NULL::bigint AS first_token_latency_ms, NULL::bigint AS response_latency_ms,
        NULL::boolean AS usage_projection_applied, NULL::integer AS error_status_code,
        NULL::text AS error_source, NULL::text AS error_id, NULL::jsonb AS raw_upstream_usage,
        NULL::jsonb AS payload_breakdown, NULL::jsonb AS payload_guard_report,
        NULL::jsonb AS latency_trace, NULL::jsonb AS error_details
    FROM usage_records r
    "#
}

pub(in crate::storage::postgres) fn structured_usage_select() -> &'static str {
    r#"
    SELECT r.id, r.platform, r.created_at, r.endpoint, r.stream, r.model,
        r.route_id, r.config_generation, r.requested_max_tokens,
        r.downstream_stop_reason,
        r.conversation_id, r.status, r.usage_source, r.total_input_tokens,
        r.compat_input_tokens, r.billable_input_tokens, r.output_tokens,
        r.cache_read_input_tokens, r.cache_creation_input_tokens,
        r.cache_creation_5m_input_tokens, r.cache_creation_1h_input_tokens,
        r.estimated_cost_usd, r.original_cost_usd, r.account_cost_usd,
        r.pricing_available, r.pricing_model, r.duration_ms, r.simulated,
        r.error_type, r.error_message, r.error_detail, r.request_api_key_id,
        r.account_label, r.account_id,
        r.credential_id, r.credential_label, r.target_id, r.target_name,
        r.route_kind, r.route_subtype, r.upstream_model, r.external_outbound_model,
        r.upstream_response_model, r.model_resolution_source, r.model_resolution_note,
        r.first_token_latency_ms, r.response_latency_ms, r.usage_projection_applied,
        r.error_status_code, r.error_source, r.error_id, r.raw_usage_source,
        r.structured_version, r.legacy_platform_present, r.platform_rollup_generation,
        COALESCE((SELECT jsonb_agg(jsonb_build_object(
            'attempt', a.ordinal, 'poolId', a.target_id, 'poolName', a.target_name,
            'outboundModel', a.outbound_model, 'status', a.status, 'action', a.action,
            'durationMs', a.duration_ms, 'errorType', a.error_type,
            'errorMessage', a.error_message, 'rawUpstreamError', a.raw_upstream_error
        ) ORDER BY a.ordinal) FROM usage_attempts a WHERE a.request_id = r.id), '[]'::jsonb) AS attempts,
        (SELECT jsonb_build_object(
            'rawCostUsd', b.raw_cost_usd, 'shapedCostUsd', b.shaped_cost_usd,
            'upliftedCostUsd', b.uplifted_cost_usd, 'profitUsd', b.profit_usd,
            'reportedCostUsd', b.reported_cost_usd, 'billableCostUsd', b.billable_cost_usd,
            'costFloorDeltaUsd', b.cost_floor_delta_usd, 'costFloorApplied', b.cost_floor_applied,
            'pricingAvailable', b.pricing_available, 'pricingModel', b.pricing_model,
            'rawUsageSource', b.raw_usage_source, 'usageProjectionMode', b.usage_projection_mode,
            'usageProjectionApplied', b.usage_projection_applied,
            'usageEstimated', b.usage_estimated, 'usageEstimateReason', b.usage_estimate_reason,
            'requestInputTokens', b.request_input_tokens,
            'streamResponseMode', b.stream_response_mode,
            'usageCandidatePath', b.usage_candidate_path,
            'bodyUsageProjectionApplied', b.body_usage_projection_applied,
            'rawCostPresent', b.raw_cost_present,
            'reportedCostPresent', b.reported_cost_present,
            'rawCostUsagePresent', EXISTS(SELECT 1 FROM usage_token_snapshots s WHERE s.request_id=r.id AND s.basis='accountBilling.rawCostUsage'),
            'rawUsage', (SELECT jsonb_build_object('totalInputTokens',s.total_input_tokens,'inputTokens',s.input_tokens,'billableInputTokens',s.billable_input_tokens,'outputTokens',s.output_tokens,'cacheReadInputTokens',s.cache_read_input_tokens,'cacheCreationInputTokens',s.cache_creation_input_tokens,'cacheCreation5mInputTokens',s.cache_creation_5m_input_tokens,'cacheCreation1hInputTokens',s.cache_creation_1h_input_tokens) FROM usage_token_snapshots s WHERE s.request_id=r.id AND s.basis='accountBilling.rawUsage'),
            'rawCostUsage', (SELECT jsonb_build_object('totalInputTokens',s.total_input_tokens,'inputTokens',s.input_tokens,'billableInputTokens',s.billable_input_tokens,'outputTokens',s.output_tokens,'cacheReadInputTokens',s.cache_read_input_tokens,'cacheCreationInputTokens',s.cache_creation_input_tokens,'cacheCreation5mInputTokens',s.cache_creation_5m_input_tokens,'cacheCreation1hInputTokens',s.cache_creation_1h_input_tokens) FROM usage_token_snapshots s WHERE s.request_id=r.id AND s.basis='accountBilling.rawCostUsage'),
            'shapedUsage', (SELECT jsonb_build_object('totalInputTokens',s.total_input_tokens,'inputTokens',s.input_tokens,'billableInputTokens',s.billable_input_tokens,'outputTokens',s.output_tokens,'cacheReadInputTokens',s.cache_read_input_tokens,'cacheCreationInputTokens',s.cache_creation_input_tokens,'cacheCreation5mInputTokens',s.cache_creation_5m_input_tokens,'cacheCreation1hInputTokens',s.cache_creation_1h_input_tokens) FROM usage_token_snapshots s WHERE s.request_id=r.id AND s.basis='accountBilling.shapedUsage'),
            'reportedUsage', (SELECT jsonb_build_object('totalInputTokens',s.total_input_tokens,'inputTokens',s.input_tokens,'billableInputTokens',s.billable_input_tokens,'outputTokens',s.output_tokens,'cacheReadInputTokens',s.cache_read_input_tokens,'cacheCreationInputTokens',s.cache_creation_input_tokens,'cacheCreation5mInputTokens',s.cache_creation_5m_input_tokens,'cacheCreation1hInputTokens',s.cache_creation_1h_input_tokens) FROM usage_token_snapshots s WHERE s.request_id=r.id AND s.basis='accountBilling.reportedUsage')
        ) FROM usage_billing b WHERE b.request_id=r.id) AS billing,
        (SELECT jsonb_build_object('totalInputTokens',s.total_input_tokens,'inputTokens',s.input_tokens,'billableInputTokens',s.billable_input_tokens,'outputTokens',s.output_tokens,'cacheReadInputTokens',s.cache_read_input_tokens,'cacheCreationInputTokens',s.cache_creation_input_tokens,'cacheCreation5mInputTokens',s.cache_creation_5m_input_tokens,'cacheCreation1hInputTokens',s.cache_creation_1h_input_tokens) FROM usage_token_snapshots s WHERE s.request_id=r.id AND s.basis='rawUsage') AS raw_usage,
        (SELECT a.payload_json FROM usage_artifacts a WHERE a.request_id=r.id AND a.kind='raw_upstream_usage' ORDER BY a.ordinal LIMIT 1) AS raw_upstream_usage,
        (SELECT a.payload_json FROM usage_artifacts a WHERE a.request_id=r.id AND a.kind='payload_breakdown' ORDER BY a.ordinal LIMIT 1) AS payload_breakdown,
        (SELECT a.payload_json FROM usage_artifacts a WHERE a.request_id=r.id AND a.kind='payload_guard_report' ORDER BY a.ordinal LIMIT 1) AS payload_guard_report,
        (SELECT l.trace FROM usage_latency_details l WHERE l.request_id=r.id) AS latency_trace,
        (SELECT jsonb_build_object(
            'publicErrorType', e.public_error_type, 'publicErrorMessage', e.public_error_message,
            'publicErrorStatusCode', e.public_error_status_code, 'metadata', e.metadata,
            'rawUpstreamError', e.raw_upstream_error
        ) FROM usage_error_details e WHERE e.request_id=r.id) AS error_details
    FROM usage_records r
    "#
}
