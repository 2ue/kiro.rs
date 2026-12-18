use super::*;
use std::collections::HashSet;

// 列清单由新写入和历史回填共用。回填不改变删除、统计及平台代次。
const COLUMNS: &str = "
    id, created_at, endpoint, stream, model, conversation_id,
    status, usage_source, total_input_tokens, compat_input_tokens, billable_input_tokens,
    output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
    cache_creation_5m_input_tokens, cache_creation_1h_input_tokens,
    estimated_cost_usd, original_cost_usd, account_cost_usd, pricing_available, pricing_model,
    duration_ms, simulated, error_type, error_message, error_detail, platform,
    request_api_key_id, credential_id, credential_label, target_id, target_name,
    route_kind, route_subtype, route_prefix, route_id, config_generation,
    requested_max_tokens, downstream_stop_reason, upstream_model, external_outbound_model,
    upstream_response_model, model_resolution_source, model_resolution_note, first_token_latency_ms,
    response_latency_ms, usage_projection_applied, error_status_code, error_source, error_id,
    raw_usage_source, detail_digest";

// Hash only the child-table inputs. PostgreSQL compares the main columns directly.
pub(in crate::storage::postgres) fn detail_digest(record: &UsageRecord) -> anyhow::Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    let presence = record.account_billing.as_ref().map(|b| {
        (
            b.raw_cost_present,
            b.reported_cost_present,
            b.raw_cost_usage_present,
        )
    });
    serde_json::to_writer(
        &mut digest,
        &(
            &record.external_attempts,
            &record.account_billing,
            presence,
            &record.raw_usage,
            &record.latency_trace,
            &record.public_error_type,
            &record.public_error_message,
            record.public_error_status_code,
            &record.raw_upstream_error,
            &record.error_metadata,
            &record.raw_upstream_usage,
            &record.payload_breakdown,
            &record.payload_guard_report,
        ),
    )?;
    Ok(digest.finalize().to_vec())
}

fn qualified(source: &str) -> String {
    COLUMNS
        .split(',')
        .map(|c| format!("{source}.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(",")
}

fn as_db_id(value: Option<u64>) -> Option<i64> {
    value.map(|value| value as i64)
}

fn incoming<'a>(
    records: &'a [UsageRecord],
    digests: &'a [Vec<u8>],
) -> anyhow::Result<QueryBuilder<'a, Postgres>> {
    anyhow::ensure!(
        records.len() == digests.len(),
        "usage digest count mismatch"
    );
    for record in records {
        for id in [
            record.account_id,
            record.credential_id,
            record.route_id,
            record.config_generation,
        ]
        .into_iter()
        .flatten()
        {
            anyhow::ensure!(
                i64::try_from(id).is_ok(),
                "用量记录 {} 的标识超出 bigint 范围",
                record.id
            );
        }
    }
    let mut query = QueryBuilder::new(format!("WITH incoming ({COLUMNS}) AS ("));
    query.push_values(records.iter().zip(digests), |mut row, (record, digest)| {
        row.push_bind(&record.id)
            .push_bind(parse_usage_created_at(record))
            .push_bind(&record.endpoint)
            .push_bind(record.stream)
            .push_bind(&record.model)
            .push_bind(&record.conversation_id)
            .push_bind(usage_status_value(record.status))
            .push_bind(usage_source_value(record.usage_source))
            .push_bind(record.total_input_tokens)
            .push_bind(record.compat_input_tokens)
            .push_bind(record.billable_input_tokens)
            .push_bind(record.output_tokens)
            .push_bind(record.cache_read_input_tokens)
            .push_bind(record.cache_creation_input_tokens)
            .push_bind(record.cache_creation_5m_input_tokens)
            .push_bind(record.cache_creation_1h_input_tokens)
            .push_bind(record.estimated_cost_usd)
            .push_bind(record.original_cost_usd)
            .push_bind(record.account_cost_usd)
            .push_bind(record.pricing_available)
            .push_bind(&record.pricing_model)
            .push_bind(u64_to_i64(record.duration_ms))
            .push_bind(record.simulated)
            .push_bind(&record.error_type)
            .push_bind(&record.error_message)
            .push_bind(&record.error_detail)
            .push_bind(record.platform.as_str())
            .push_bind(&record.request_api_key_id)
            .push_bind(as_db_id(record.credential_id))
            .push_bind(&record.credential_label)
            .push_bind(as_db_id(record.account_id))
            .push_bind(&record.account_name)
            .push_bind(record.route_kind.map(usage_route_kind_value))
            .push_bind(
                record
                    .route_subtype
                    .map(|UsageRouteSubtype::Account| "account"),
            )
            .push_bind(usage_route_prefix_for_endpoint(&record.endpoint))
            .push_bind(as_db_id(record.route_id))
            .push_bind(as_db_id(record.config_generation))
            .push_bind(record.requested_max_tokens)
            .push_bind(&record.downstream_stop_reason)
            .push_bind(&record.upstream_model)
            .push_bind(&record.external_outbound_model)
            .push_bind(&record.upstream_response_model)
            .push_bind(&record.model_resolution_source)
            .push_bind(&record.model_resolution_note)
            .push_bind(u64_to_i64_opt(record.first_token_latency_ms))
            .push_bind(u64_to_i64_opt(record.response_latency_ms))
            .push_bind(record.usage_projection_applied)
            .push_bind(record.error_status_code.map(i32::from))
            .push_bind(&record.error_source)
            .push_bind(&record.error_id)
            .push_bind(
                record
                    .account_billing
                    .as_ref()
                    .map(|billing| billing.raw_usage_source.as_str()),
            )
            .push_bind(digest);
    });
    query.push(") ");
    Ok(query)
}

fn assignments(source: &str) -> String {
    COLUMNS
        .split(',')
        .skip(1)
        .map(|name| {
            let name = name.trim();
            format!("{name} = {source}.{name}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(in crate::storage::postgres) async fn upsert_batch(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
    digests: &[Vec<u8>],
) -> anyhow::Result<HashSet<String>> {
    anyhow::ensure!(
        records.len() == digests.len(),
        "usage digest count mismatch"
    );
    let mut applied = HashSet::with_capacity(records.len());
    let insert = format!(
        r#"
        INSERT INTO usage_records ({COLUMNS}, structured_version, platform_rollup_generation, legacy_platform_present)
        SELECT incoming.*, 1, 1, true FROM incoming
        WHERE created_at >= COALESCE((
            SELECT MAX(cutoff_at) FROM usage_cleanup_watermarks
            WHERE scope IN ('soft_delete_created_at', 'soft_delete_created_at:platform:' || incoming.platform)
        ), '-infinity'::timestamptz)
        ORDER BY id
        ON CONFLICT (id) DO UPDATE SET {},
            structured_version=1, platform_rollup_generation=1, legacy_platform_present=true,
            data=NULL, updated_at=now()
        WHERE usage_records.deleted_at IS NULL AND usage_records.rollup_active
          AND (usage_records.structured_version = 0 OR usage_records.platform_rollup_generation = 0
               OR NOT usage_records.legacy_platform_present
               OR ROW({}) IS DISTINCT FROM ROW({}))
        RETURNING id
    "#,
        assignments("EXCLUDED"),
        qualified("usage_records"),
        qualified("EXCLUDED")
    );
    for (chunk, hashes) in records.chunks(1000).zip(digests.chunks(1000)) {
        let mut query = incoming(chunk, hashes)?;
        let ids = query
            .push(&insert)
            .build_query_scalar::<String>()
            .persistent(false)
            .fetch_all(&mut **tx)
            .await?;
        applied.extend(ids);
    }
    Ok(applied)
}

pub(in crate::storage::postgres) async fn backfill_batch(
    tx: &mut Transaction<'_, Postgres>,
    records: &[UsageRecord],
    with_platform: &[String],
) -> anyhow::Result<()> {
    for chunk in records.chunks(1000) {
        let hashes = chunk
            .iter()
            .map(detail_digest)
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut query = incoming(chunk, &hashes)?;
        query.push("UPDATE usage_records AS old SET ").push(assignments("incoming"))
            .push(", legacy_platform_present = old.id = ANY(").push_bind(with_platform.to_vec())
            .push("), data=NULL, structured_version=1, updated_at=now() FROM incoming WHERE old.id=incoming.id AND old.structured_version=0");
        let applied = query.build().persistent(false).execute(&mut **tx).await?;
        anyhow::ensure!(
            applied.rows_affected() == chunk.len() as u64,
            "回填期间用量版本发生变化"
        );
    }
    Ok(())
}
