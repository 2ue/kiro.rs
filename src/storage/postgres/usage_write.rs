#[allow(unused_imports)]
use super::*;

type UsageCoverageChecks = Arc<parking_lot::Mutex<Vec<(Option<DateTime<Utc>>, bool)>>>;
type UsageSnapshotCoverage = Arc<tokio::sync::OnceCell<(String, Platform, UsagePlatformCoverage)>>;

#[derive(Debug, Clone)]
pub struct PostgresUsageStore {
    pub(super) store: Arc<PostgresStore>,
    pub(super) platform: Option<Platform>,
    pub(super) read_snapshot: Option<String>,
    pub(super) snapshot_coverage: UsageSnapshotCoverage,
    pub(super) snapshot_gate: Arc<tokio::sync::Semaphore>,
    pub(super) coverage_checks: UsageCoverageChecks,
}

impl PostgresUsageStore {
    pub fn new(store: Arc<PostgresStore>) -> Self {
        Self {
            store,
            platform: None,
            read_snapshot: None,
            snapshot_coverage: Arc::new(tokio::sync::OnceCell::new()),
            snapshot_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            coverage_checks: Arc::new(parking_lot::Mutex::new(Vec::new())),
        }
    }

    #[cfg(test)]
    pub async fn record(&self, record: UsageRecord) -> anyhow::Result<()> {
        self.record_batch(vec![record]).await
    }

    pub async fn record_batch(&self, records: Vec<UsageRecord>) -> anyhow::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let started_at = std::time::Instant::now();
        let input_count = records.len();
        let mut records_by_id: HashMap<String, UsageRecord> = HashMap::with_capacity(records.len());
        for record in records {
            records_by_id.insert(record.id.clone(), record);
        }
        let mut records: Vec<UsageRecord> = records_by_id.into_values().collect();
        records.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
        let digests = records
            .iter()
            .map(super::usage_storage::detail_digest)
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut tx = self.store.pool().begin().await?;
        acquire_usage_writer_commit_guard(&mut tx).await?;
        acquire_usage_record_commit_guards(&mut tx, &ids).await?;
        let old_rows = sqlx::query(
            "SELECT id, detail_digest FROM usage_records WHERE id = ANY($1) AND deleted_at IS NULL AND rollup_active ORDER BY id FOR UPDATE",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        let prior_details = old_rows
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get::<String, _>("id")?,
                    row.try_get::<Option<Vec<u8>>, _>("detail_digest")?,
                ))
            })
            .collect::<Result<HashMap<_, _>, sqlx::Error>>()?;
        let old_ids = prior_details.keys().cloned().collect::<Vec<_>>();
        let old_records = super::usage_storage::load_usage_records_by_ids(&mut tx, old_ids).await?;
        let mut structured_old_records = HashMap::with_capacity(old_records.len());
        for (record, include_platform, crossed) in old_records {
            let id = record.id.clone();
            structured_old_records.insert(id, (record, include_platform, crossed > 0));
        }

        let mut uncertain_platforms = std::collections::BTreeMap::<Platform, DateTime<Utc>>::new();
        let mut rollups = UsageRollupBatchDelta::default();
        let mut platform_rollups =
            std::collections::BTreeMap::<Platform, UsageRollupBatchDelta>::new();
        let applied = super::usage_storage::upsert_batch(&mut tx, &records, &digests).await?;
        let mut changed_details = Vec::new();
        let mut corrected = Vec::new();
        for (record, digest) in records.into_iter().zip(digests) {
            if !applied.contains(&record.id) {
                continue;
            }
            if let Some((old_record, include_platform, crossed)) =
                structured_old_records.get(&record.id)
            {
                rollups.add_record_with_platform(old_record, -1, *include_platform);
                if !*crossed {
                    let boundary = Utc::now()
                        .max(parse_usage_created_at(old_record) + ChronoDuration::microseconds(1))
                        .max(parse_usage_created_at(&record) + ChronoDuration::microseconds(1));
                    uncertain_platforms
                        .entry(old_record.platform)
                        .and_modify(|value| *value = (*value).max(boundary))
                        .or_insert(boundary);
                }
                if *crossed {
                    platform_rollups
                        .entry(old_record.platform)
                        .or_default()
                        .add_record_with_platform(old_record, -1, *include_platform);
                }
            }
            rollups.add_record(&record, 1);
            platform_rollups
                .entry(record.platform)
                .or_default()
                .add_record(&record, 1);
            if let Some(previous) = prior_details.get(&record.id) {
                if previous.as_ref() == Some(&digest) {
                    continue;
                }
                corrected.push(record.id.clone());
            }
            changed_details.push(record);
        }
        super::usage_storage::write_details(&mut tx, &changed_details, &corrected).await?;
        rollups.apply(&mut tx).await?;
        for (platform, delta) in platform_rollups {
            delta
                .apply_target(&mut tx, UsageRollupTarget::Platform(platform))
                .await?;
        }
        for (platform, boundary) in uncertain_platforms {
            sqlx::query("UPDATE usage_platform_coverage SET totals_exact=FALSE,r6_source_exact=FALSE,exact_from=GREATEST(exact_from,$2),source='untracked_legacy_update',generation=generation+1,updated_at=now() WHERE platform=$1")
                .bind(platform.as_str()).bind(boundary).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let elapsed = started_at.elapsed();
        if elapsed >= std::time::Duration::from_millis(500)
            || (input_count > 1 && elapsed >= std::time::Duration::from_millis(250))
        {
            tracing::warn!(
                input_count,
                persisted_count = applied.len(),
                elapsed_ms = elapsed.as_millis() as u64,
                "PgSQL usage 批量写入耗时较长"
            );
        } else if elapsed >= std::time::Duration::from_millis(100) {
            tracing::debug!(
                input_count,
                persisted_count = applied.len(),
                elapsed_ms = elapsed.as_millis() as u64,
                "PgSQL usage 批量写入耗时略高"
            );
        }
        Ok(())
    }
}

pub(super) fn apply_usage_record_legacy_cost_compatibility(record: &mut UsageRecord) {
    if record.original_cost_usd != 0.0 {
        return;
    }

    if let Some(account_billing) = record
        .account_billing
        .as_ref()
        .filter(|billing| billing.raw_cost_usd != 0.0)
    {
        record.original_cost_usd = account_billing.raw_cost_usd;
        return;
    }

    if record.estimated_cost_usd != 0.0 {
        record.original_cost_usd = record.estimated_cost_usd;
    }
}

#[cfg(test)]
pub(super) async fn upsert_usage_record_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: &UsageRecord,
) -> anyhow::Result<bool> {
    Ok(super::usage_storage::upsert_batch(
        tx,
        std::slice::from_ref(record),
        &[super::usage_storage::detail_digest(record)?],
    )
    .await?
    .contains(&record.id))
}
