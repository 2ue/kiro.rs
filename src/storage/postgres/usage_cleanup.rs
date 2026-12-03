#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone)]
pub struct UsageCleanupPreview {
    pub matched_rows: u64,
    pub oldest_created_at: Option<DateTime<Utc>>,
    pub newest_created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageCleanupBatchResult {
    pub processed_rows: u64,
    /// `None` means a full batch was processed and no completion probe was needed.
    /// A short or empty batch always carries an explicit existence-probe result.
    pub has_remaining: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct UsageCleanupJobRow {
    pub job_id: String,
    pub mode: String,
    pub include_summary: bool,
    pub cutoff_at: DateTime<Utc>,
    pub batch_size: usize,
    pub max_batches: usize,
    pub max_rows: Option<u64>,
    pub pause_ms_between_batches: u64,
    pub status: String,
    pub phase: String,
    pub matched_rows: Option<u64>,
    pub remaining_rows: Option<u64>,
    pub processed_rows: u64,
    pub last_batch_rows: u64,
    pub batches: usize,
    pub cancel_requested: bool,
    pub stop_reason: Option<String>,
    pub last_error: Option<String>,
    pub redis_deleted_keys: usize,
    pub redis_delete_commands: usize,
    pub redis_max_command_keys: usize,
    pub redis_scan_passes: usize,
    pub redis_used_del_fallback: bool,
    pub redis_pass_limit_reached: bool,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub lease_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewUsageCleanupJob<'a> {
    pub job_id: &'a str,
    pub mode: &'a str,
    pub include_summary: bool,
    pub cutoff_at: DateTime<Utc>,
    pub batch_size: usize,
    pub max_batches: usize,
    pub max_rows: Option<u64>,
    pub pause_ms_between_batches: u64,
}

#[derive(Debug, Clone)]
pub struct UsageCleanupJobProgress<'a> {
    pub job_id: &'a str,
    pub worker_id: &'a str,
    pub status: &'a str,
    pub phase: &'a str,
    pub processed_rows: u64,
    pub last_batch_rows: u64,
    pub batches: usize,
    pub remaining_rows: Option<u64>,
    pub stop_reason: Option<&'a str>,
    pub last_error: Option<&'a str>,
    pub redis_deleted_keys: usize,
    pub redis_delete_commands: usize,
    pub redis_max_command_keys: usize,
    pub redis_scan_passes: usize,
    pub redis_used_del_fallback: bool,
    pub redis_pass_limit_reached: bool,
    pub finished: bool,
}

impl PostgresUsageStore {
    pub async fn create_cleanup_job(&self, job: NewUsageCleanupJob<'_>) -> anyhow::Result<bool> {
        let result = sqlx::query(
            r#"
            INSERT INTO usage_cleanup_jobs (
                job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                pause_ms_between_batches, status, phase, started_at, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'queued', 'postgres', now(), now())
            ON CONFLICT DO NOTHING
            "#,
        )
        .bind(job.job_id)
        .bind(job.mode)
        .bind(job.include_summary)
        .bind(job.cutoff_at)
        .bind(usize_to_i64(job.batch_size))
        .bind(usize_to_i64(job.max_batches))
        .bind(job.max_rows.map(u64_to_i64))
        .bind(u64_to_i64(job.pause_ms_between_batches))
        .execute(self.store.pool())
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn latest_cleanup_job(&self) -> anyhow::Result<Option<UsageCleanupJobRow>> {
        let row = sqlx::query(
            r#"
            SELECT job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                   pause_ms_between_batches, status, phase, matched_rows,
                   remaining_rows, processed_rows, last_batch_rows, batches,
                   cancel_requested, stop_reason, last_error, redis_deleted_keys,
                   redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                   redis_used_del_fallback, redis_pass_limit_reached,
                   started_at, updated_at, finished_at,
                   lease_until
            FROM usage_cleanup_jobs
            ORDER BY started_at DESC, job_id DESC
            LIMIT 1
            "#,
        )
        .fetch_optional(self.store.pool())
        .await?;
        row.map(usage_cleanup_job_from_row).transpose()
    }

    pub async fn cleanup_job(&self, job_id: &str) -> anyhow::Result<Option<UsageCleanupJobRow>> {
        let row = sqlx::query(
            r#"
            SELECT job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                   pause_ms_between_batches, status, phase, matched_rows,
                   remaining_rows, processed_rows, last_batch_rows, batches,
                   cancel_requested, stop_reason, last_error, redis_deleted_keys,
                   redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                   redis_used_del_fallback, redis_pass_limit_reached,
                   started_at, updated_at, finished_at,
                   lease_until
            FROM usage_cleanup_jobs
            WHERE job_id = $1
            "#,
        )
        .bind(job_id)
        .fetch_optional(self.store.pool())
        .await?;
        row.map(usage_cleanup_job_from_row).transpose()
    }

    pub async fn recoverable_cleanup_job(&self) -> anyhow::Result<Option<UsageCleanupJobRow>> {
        let row = sqlx::query(
            r#"
            SELECT job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                   pause_ms_between_batches, status, phase, matched_rows,
                   remaining_rows, processed_rows, last_batch_rows, batches,
                   cancel_requested, stop_reason, last_error, redis_deleted_keys,
                   redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                   redis_used_del_fallback, redis_pass_limit_reached,
                   started_at, updated_at, finished_at,
                   lease_until
            FROM usage_cleanup_jobs
            WHERE status = 'queued'
               OR (
                    status = 'running'
                    AND (lease_until IS NULL OR lease_until < now())
               )
            ORDER BY started_at ASC, job_id ASC
            LIMIT 1
            "#,
        )
        .fetch_optional(self.store.pool())
        .await?;
        row.map(usage_cleanup_job_from_row).transpose()
    }

    pub async fn claim_cleanup_job(
        &self,
        job_id: &str,
        worker_id: &str,
        lease_secs: u64,
    ) -> anyhow::Result<Option<UsageCleanupJobRow>> {
        let row = sqlx::query(
            r#"
            UPDATE usage_cleanup_jobs
            SET status = 'running',
                lease_owner = $2,
                lease_until = now() + ($3::bigint * interval '1 second'),
                updated_at = now()
            WHERE job_id = $1
              AND (
                    status = 'queued'
                    OR (status = 'running' AND (lease_until IS NULL OR lease_until < now()))
              )
            RETURNING job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                      pause_ms_between_batches, status, phase, matched_rows,
                      remaining_rows, processed_rows, last_batch_rows, batches,
                      cancel_requested, stop_reason, last_error, redis_deleted_keys,
                      redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                      redis_used_del_fallback, redis_pass_limit_reached,
                      started_at, updated_at, finished_at,
                      lease_until
            "#,
        )
        .bind(job_id)
        .bind(worker_id)
        .bind(u64_to_i64(lease_secs.max(1)))
        .fetch_optional(self.store.pool())
        .await?;
        row.map(usage_cleanup_job_from_row).transpose()
    }

    pub async fn update_cleanup_job_progress(
        &self,
        progress: UsageCleanupJobProgress<'_>,
        lease_secs: u64,
    ) -> anyhow::Result<Option<bool>> {
        let row = sqlx::query(
            r#"
            UPDATE usage_cleanup_jobs
            SET status = $3,
                phase = $4,
                processed_rows = $5,
                last_batch_rows = $6,
                batches = $7,
                remaining_rows = $8,
                matched_rows = CASE
                    WHEN $17 AND $8::bigint = 0 THEN COALESCE(matched_rows, $5)
                    ELSE matched_rows
                END,
                stop_reason = $9,
                last_error = $10,
                redis_deleted_keys = $11,
                redis_delete_commands = $12,
                redis_max_command_keys = $13,
                redis_scan_passes = $14,
                redis_used_del_fallback = $15,
                redis_pass_limit_reached = $16,
                lease_until = CASE
                    WHEN $17 THEN NULL
                    ELSE now() + ($18::bigint * interval '1 second')
                END,
                lease_owner = CASE WHEN $17 THEN NULL ELSE lease_owner END,
                finished_at = CASE WHEN $17 THEN now() ELSE NULL END,
                updated_at = now()
            WHERE job_id = $1
              AND lease_owner = $2
            RETURNING cancel_requested
            "#,
        )
        .bind(progress.job_id)
        .bind(progress.worker_id)
        .bind(progress.status)
        .bind(progress.phase)
        .bind(u64_to_i64(progress.processed_rows))
        .bind(u64_to_i64(progress.last_batch_rows))
        .bind(usize_to_i64(progress.batches))
        .bind(progress.remaining_rows.map(u64_to_i64))
        .bind(progress.stop_reason)
        .bind(progress.last_error)
        .bind(usize_to_i64(progress.redis_deleted_keys))
        .bind(usize_to_i64(progress.redis_delete_commands))
        .bind(usize_to_i64(progress.redis_max_command_keys))
        .bind(usize_to_i64(progress.redis_scan_passes))
        .bind(progress.redis_used_del_fallback)
        .bind(progress.redis_pass_limit_reached)
        .bind(progress.finished)
        .bind(u64_to_i64(lease_secs.max(1)))
        .fetch_optional(self.store.pool())
        .await?;
        row.map(|row| row.try_get("cancel_requested"))
            .transpose()
            .map_err(Into::into)
    }

    pub async fn renew_cleanup_job_lease(
        &self,
        job_id: &str,
        worker_id: &str,
        lease_secs: u64,
    ) -> anyhow::Result<Option<bool>> {
        let row = sqlx::query(
            r#"
            UPDATE usage_cleanup_jobs
            SET lease_until = now() + ($3::bigint * interval '1 second'),
                updated_at = now()
            WHERE job_id = $1
              AND lease_owner = $2
              AND status = 'running'
            RETURNING cancel_requested
            "#,
        )
        .bind(job_id)
        .bind(worker_id)
        .bind(u64_to_i64(lease_secs.max(1)))
        .fetch_optional(self.store.pool())
        .await?;
        row.map(|row| row.try_get("cancel_requested"))
            .transpose()
            .map_err(Into::into)
    }

    pub async fn request_cleanup_cancel(
        &self,
        job_id: &str,
    ) -> anyhow::Result<Option<UsageCleanupJobRow>> {
        let row = sqlx::query(
            r#"
            UPDATE usage_cleanup_jobs
            SET cancel_requested = true,
                status = CASE WHEN status = 'queued' THEN 'cancelled' ELSE status END,
                stop_reason = CASE
                    WHEN status = 'queued' THEN 'cancel_requested_before_start'
                    ELSE stop_reason
                END,
                finished_at = CASE WHEN status = 'queued' THEN now() ELSE finished_at END,
                lease_owner = CASE WHEN status = 'queued' THEN NULL ELSE lease_owner END,
                lease_until = CASE WHEN status = 'queued' THEN NULL ELSE lease_until END,
                updated_at = now()
            WHERE job_id = $1
              AND status IN ('queued', 'running')
            RETURNING job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                      pause_ms_between_batches, status, phase, matched_rows,
                      remaining_rows, processed_rows, last_batch_rows, batches,
                      cancel_requested, stop_reason, last_error, redis_deleted_keys,
                      redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                      redis_used_del_fallback, redis_pass_limit_reached,
                      started_at, updated_at, finished_at,
                      lease_until
            "#,
        )
        .bind(job_id)
        .fetch_optional(self.store.pool())
        .await?;
        row.map(usage_cleanup_job_from_row).transpose()
    }

    pub async fn requeue_cleanup_job(
        &self,
        job_id: &str,
    ) -> anyhow::Result<Option<UsageCleanupJobRow>> {
        let row = sqlx::query(
            r#"
            UPDATE usage_cleanup_jobs
            SET status = 'queued',
                cancel_requested = false,
                stop_reason = NULL,
                last_error = NULL,
                redis_pass_limit_reached = false,
                finished_at = NULL,
                lease_owner = NULL,
                lease_until = NULL,
                updated_at = now()
            WHERE job_id = $1
              AND status IN ('failed', 'cancelled', 'paused')
            RETURNING job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                      pause_ms_between_batches, status, phase, matched_rows,
                      remaining_rows, processed_rows, last_batch_rows, batches,
                      cancel_requested, stop_reason, last_error, redis_deleted_keys,
                      redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                      redis_used_del_fallback, redis_pass_limit_reached,
                      started_at, updated_at, finished_at,
                      lease_until
            "#,
        )
        .bind(job_id)
        .fetch_optional(self.store.pool())
        .await?;
        row.map(usage_cleanup_job_from_row).transpose()
    }

    pub async fn preview_soft_delete_cleanup(
        &self,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<UsageCleanupPreview> {
        let row = sqlx::query(
            r#"
            SELECT
                COUNT(*)::bigint AS matched_rows,
                MIN(created_at) AS oldest_created_at,
                MAX(created_at) AS newest_created_at
            FROM usage_records
            WHERE deleted_at IS NULL
              AND created_at < $1
            "#,
        )
        .bind(cutoff)
        .fetch_one(self.store.pool())
        .await?;
        cleanup_preview_from_row(row)
    }

    pub async fn preview_hard_delete_cleanup(
        &self,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<UsageCleanupPreview> {
        let row = sqlx::query(
            r#"
            SELECT
                COUNT(*)::bigint AS matched_rows,
                MIN(created_at) AS oldest_created_at,
                MAX(created_at) AS newest_created_at
            FROM usage_records
            WHERE (
                (deleted_at IS NULL AND created_at < $1)
                OR (deleted_at IS NOT NULL AND deleted_at < $1)
            )
            "#,
        )
        .bind(cutoff)
        .fetch_one(self.store.pool())
        .await?;
        cleanup_preview_from_row(row)
    }

    pub async fn advance_soft_delete_cleanup_watermark(
        &self,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<DateTime<Utc>> {
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        let effective_cutoff = sqlx::query_scalar(
            r#"
            WITH advanced AS (
                INSERT INTO usage_cleanup_watermarks (scope, cutoff_at, updated_at)
                VALUES ($1, $2, now())
                ON CONFLICT (scope) DO UPDATE
                SET cutoff_at = EXCLUDED.cutoff_at,
                    updated_at = now()
                WHERE EXCLUDED.cutoff_at > usage_cleanup_watermarks.cutoff_at
                RETURNING cutoff_at
            )
            SELECT COALESCE(
                (SELECT cutoff_at FROM advanced),
                (SELECT cutoff_at FROM usage_cleanup_watermarks WHERE scope = $1)
            )
            "#,
        )
        .bind(USAGE_SOFT_DELETE_WATERMARK_SCOPE)
        .bind(cutoff)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(effective_cutoff)
    }

    pub async fn soft_delete_cleanup_watermark(&self) -> anyhow::Result<Option<DateTime<Utc>>> {
        sqlx::query_scalar("SELECT cutoff_at FROM usage_cleanup_watermarks WHERE scope = $1")
            .bind(USAGE_SOFT_DELETE_WATERMARK_SCOPE)
            .fetch_optional(self.store.pool())
            .await
            .map_err(Into::into)
    }

    #[cfg(test)]
    pub async fn soft_delete_cleanup_batch(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> anyhow::Result<UsageCleanupBatchResult> {
        self.soft_delete_cleanup_batch_with_summary(cutoff, batch_size, true)
            .await
    }

    /// Soft-delete detail rows while keeping their already-materialized summaries.
    /// This is the path used by the admin cleanup job unless the caller explicitly
    /// asks to clear all historical summaries.
    pub async fn soft_delete_cleanup_batch_preserving_summary(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> anyhow::Result<UsageCleanupBatchResult> {
        self.soft_delete_cleanup_batch_with_summary(cutoff, batch_size, false)
            .await
    }

    pub(super) async fn soft_delete_cleanup_batch_with_summary(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
        include_summary: bool,
    ) -> anyhow::Result<UsageCleanupBatchResult> {
        if let Err(err) = self.advance_soft_delete_cleanup_watermark(cutoff).await {
            if is_postgres_cleanup_retryable_timeout_error(&err) {
                return Ok(UsageCleanupBatchResult {
                    processed_rows: 0,
                    has_remaining: Some(true),
                });
            }
            return Err(err);
        }
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        if !try_acquire_usage_cleanup_commit_guard(&mut tx).await? {
            tx.rollback().await?;
            return Ok(UsageCleanupBatchResult {
                processed_rows: 0,
                has_remaining: Some(true),
            });
        }
        let batch_result = async {
            let victim_rows = sqlx::query(
                r#"
                WITH victims AS (
                    SELECT id, platform, data, rollup_active
                    FROM usage_records
                    WHERE deleted_at IS NULL
                      AND created_at < $1
                    ORDER BY created_at ASC, id ASC
                    LIMIT $2
                    FOR UPDATE SKIP LOCKED
                )
                UPDATE usage_records AS u
                SET deleted_at = now(),
                    rollup_active = CASE WHEN $3 THEN false ELSE true END,
                    updated_at = now()
                FROM victims AS v
                WHERE u.id = v.id
                RETURNING v.platform, v.data, v.rollup_active
                "#,
            )
            .bind(cutoff)
            .bind(usize_to_i64(batch_size))
            .bind(include_summary)
            .fetch_all(&mut *tx)
            .await?;
            let processed_rows = victim_rows.len() as u64;
            if include_summary {
                let mut rollups = UsageRollupBatchDelta::default();
                for row in victim_rows {
                    if row.try_get::<bool, _>("rollup_active")? {
                        let value: serde_json::Value = row.try_get("data")?;
                        let include_platform = value.get("platform").is_some();
                        let mut record: UsageRecord = serde_json::from_value(value)?;
                        record.platform =
                            serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
                        apply_usage_record_legacy_cost_compatibility(&mut record);
                        rollups.add_record_with_platform(&record, -1, include_platform);
                    }
                }
                rollups.apply(&mut tx).await?;
            }
            let has_remaining = if processed_rows < batch_size as u64 {
                Some(
                    sqlx::query_scalar::<_, bool>(
                        r#"
                        SELECT EXISTS (
                            SELECT 1
                            FROM usage_records
                            WHERE deleted_at IS NULL
                              AND created_at < $1
                        )
                        "#,
                    )
                    .bind(cutoff)
                    .fetch_one(&mut *tx)
                    .await?,
                )
            } else {
                None
            };
            anyhow::Ok(UsageCleanupBatchResult {
                processed_rows,
                has_remaining,
            })
        }
        .await;
        let batch_result = match batch_result {
            Ok(result) => result,
            Err(err) => {
                if is_postgres_cleanup_retryable_timeout_error(&err) {
                    tx.rollback().await?;
                    return Ok(UsageCleanupBatchResult {
                        processed_rows: 0,
                        has_remaining: Some(true),
                    });
                }
                return Err(err);
            }
        };
        tx.commit().await?;
        Ok(batch_result)
    }

    pub async fn soft_delete_cleanup_has_remaining(
        &self,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM usage_records
                WHERE deleted_at IS NULL
                  AND created_at < $1
            )
            "#,
        )
        .bind(cutoff)
        .fetch_one(self.store.pool())
        .await
        .map_err(Into::into)
    }

    #[cfg(test)]
    pub async fn hard_delete_cleanup_batch(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> anyhow::Result<UsageCleanupBatchResult> {
        self.hard_delete_cleanup_batch_with_summary(cutoff, batch_size, true)
            .await
    }

    /// Physically delete matching detail rows without touching rollups. This
    /// includes active rows matched by `created_at` and older tombstones matched
    /// by `deleted_at`; the admin cleanup worker uses this default-preserving
    /// path and leaves rollups unchanged.
    pub async fn hard_delete_cleanup_batch_preserving_summary(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
    ) -> anyhow::Result<UsageCleanupBatchResult> {
        self.hard_delete_cleanup_batch_with_summary(cutoff, batch_size, false)
            .await
    }

    pub(super) async fn hard_delete_cleanup_batch_with_summary(
        &self,
        cutoff: DateTime<Utc>,
        batch_size: usize,
        include_summary: bool,
    ) -> anyhow::Result<UsageCleanupBatchResult> {
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        if !try_acquire_usage_cleanup_commit_guard(&mut tx).await? {
            tx.rollback().await?;
            return Ok(UsageCleanupBatchResult {
                processed_rows: 0,
                has_remaining: Some(true),
            });
        }
        let batch_result = async {
            let victim_rows = sqlx::query(
                r#"
                WITH victims AS (
                    SELECT id, platform, data, rollup_active
                    FROM usage_records
                    WHERE (
                        (deleted_at IS NULL AND created_at < $1)
                        OR (deleted_at IS NOT NULL AND deleted_at < $1)
                    )
                    ORDER BY COALESCE(deleted_at, created_at) ASC, id ASC
                    LIMIT $2
                    FOR UPDATE SKIP LOCKED
                )
                DELETE FROM usage_records AS u
                USING victims AS v
                WHERE u.id = v.id
                RETURNING v.platform, v.data, v.rollup_active
                "#,
            )
            .bind(cutoff)
            .bind(usize_to_i64(batch_size))
            .fetch_all(&mut *tx)
            .await?;
            let processed_rows = victim_rows.len() as u64;
            if include_summary {
                let mut rollups = UsageRollupBatchDelta::default();
                for row in victim_rows {
                    if row.try_get::<bool, _>("rollup_active")? {
                        let value: serde_json::Value = row.try_get("data")?;
                        let include_platform = value.get("platform").is_some();
                        let mut record: UsageRecord = serde_json::from_value(value)?;
                        record.platform =
                            serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
                        apply_usage_record_legacy_cost_compatibility(&mut record);
                        rollups.add_record_with_platform(&record, -1, include_platform);
                    }
                }
                rollups.apply(&mut tx).await?;
            }
            let has_remaining = if processed_rows < batch_size as u64 {
                Some(
                    sqlx::query_scalar::<_, bool>(
                        r#"
                        SELECT EXISTS (
                            SELECT 1
                            FROM usage_records
                            WHERE (
                                (deleted_at IS NULL AND created_at < $1)
                                OR (deleted_at IS NOT NULL AND deleted_at < $1)
                            )
                        )
                        "#,
                    )
                    .bind(cutoff)
                    .fetch_one(&mut *tx)
                    .await?,
                )
            } else {
                None
            };
            anyhow::Ok(UsageCleanupBatchResult {
                processed_rows,
                has_remaining,
            })
        }
        .await;
        let batch_result = match batch_result {
            Ok(result) => result,
            Err(err) => {
                if is_postgres_cleanup_retryable_timeout_error(&err) {
                    tx.rollback().await?;
                    return Ok(UsageCleanupBatchResult {
                        processed_rows: 0,
                        has_remaining: Some(true),
                    });
                }
                return Err(err);
            }
        };
        tx.commit().await?;
        Ok(batch_result)
    }

    pub async fn hard_delete_cleanup_has_remaining(
        &self,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM usage_records
                WHERE (
                    (deleted_at IS NULL AND created_at < $1)
                    OR (deleted_at IS NOT NULL AND deleted_at < $1)
                )
            )
            "#,
        )
        .bind(cutoff)
        .fetch_one(self.store.pool())
        .await
        .map_err(Into::into)
    }

    /// Recreate persisted usage aggregates from the currently visible detail rows.
    ///
    /// Summary-inclusive cleanup first soft-deletes rows older than its cutoff. New
    /// traffic may still be accepted after that cutoff, so a plain TRUNCATE of the
    /// rollup tables would erase fresh rollups and make the live service look empty
    /// until enough new writes accumulate. Rebuilding from active details in the
    /// same reset transaction preserves those post-cutoff records.
    /// Recomputes the overview total columns (`account_cost_usd`, `account_raw_tokens`) of both
    /// rollup tables from active detail rows. Zeroing first keeps the command idempotent;
    /// every other rollup column is left untouched. Runs under the usage cleanup commit
    /// guard so concurrent writers cannot interleave partial sums.
    pub async fn backfill_usage_overview_totals(&self) -> anyhow::Result<u64> {
        let mut tx = self.store.pool().begin().await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        if let Some((summarized, live)) = usage_rollups_exceed_live_records(&mut tx).await? {
            return Err(rebuild_refused_after_retention(
                "usage-overview-totals-backfill",
                summarized,
                live,
            ));
        }
        let scanned = backfill_usage_overview_totals_in_tx(&mut tx).await?;
        mark_usage_overview_totals_backfilled(&mut tx).await?;
        tx.commit().await?;
        Ok(scanned)
    }

    /// Physically deletes usage detail rows (active rows by `created_at`, tombstones by
    /// `deleted_at`) older than `retention`, oldest first, in one bounded batch. Rollups are
    /// kept, so overview and trends keep their history; only the per-request detail goes.
    /// Returns the number of removed rows; `limit` rows means there may be more.
    pub async fn delete_expired_usage_records(
        &self,
        retention: std::time::Duration,
        limit: usize,
    ) -> anyhow::Result<u64> {
        let limit = limit.clamp(1, USAGE_RETENTION_MAX_BATCH);
        let retention_secs = i64::try_from(retention.as_secs())
            .map_err(|_| anyhow::anyhow!("用量明细保留时长超出 PgSQL 范围"))?;
        let cutoff = Utc::now() - ChronoDuration::seconds(retention_secs);
        let result = self
            .hard_delete_cleanup_batch_preserving_summary(cutoff, limit)
            .await?;
        Ok(result.processed_rows)
    }

    /// Prunes per-conversation rollup rows (`dimension = 'conversation'`, one row per
    /// conversation, never time-bucketed) whose last activity is older than `retention`.
    /// They only feed the "top conversations" list, so dropping stale ones keeps that table
    /// from growing forever once detail retention is on. Bounded by `limit` rows per call.
    pub async fn delete_stale_conversation_rollups(
        &self,
        retention: std::time::Duration,
        limit: usize,
    ) -> anyhow::Result<u64> {
        let limit = limit.clamp(1, USAGE_RETENTION_MAX_BATCH);
        let retention_secs = i64::try_from(retention.as_secs())
            .map_err(|_| anyhow::anyhow!("用量明细保留时长超出 PgSQL 范围"))?;
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        let removed = sqlx::query(
            r#"
            WITH stale AS (
                SELECT dimension_key
                FROM usage_rollup_totals
                WHERE dimension = 'conversation'
                  AND updated_at < now() - ($1::bigint * interval '1 second')
                ORDER BY updated_at ASC
                LIMIT $2
                FOR UPDATE SKIP LOCKED
            )
            DELETE FROM usage_rollup_totals AS rollup
            USING stale
            WHERE rollup.dimension = 'conversation'
              AND rollup.dimension_key = stale.dimension_key
            "#,
        )
        .bind(retention_secs)
        .bind(usize_to_i64(limit))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(removed)
    }
}

pub(super) fn cleanup_preview_from_row(row: PgRow) -> anyhow::Result<UsageCleanupPreview> {
    let matched_rows = row_i64_to_u64(&row, "matched_rows")?;
    Ok(UsageCleanupPreview {
        matched_rows,
        oldest_created_at: row.try_get("oldest_created_at")?,
        newest_created_at: row.try_get("newest_created_at")?,
    })
}

pub(super) async fn usage_cleanup_commit_lock_id(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<i64> {
    Ok(USAGE_CLEANUP_COMMIT_LOCK_ID ^ usage_advisory_lock_scope(tx).await?)
}

pub(super) fn usage_record_commit_lock_id(id: &str, scope: i64) -> i64 {
    let digest = Sha256::digest(id.as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes) ^ USAGE_RECORD_COMMIT_LOCK_DOMAIN ^ scope
}

pub(super) async fn acquire_usage_record_commit_guards(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[String],
) -> anyhow::Result<()> {
    let scope = usage_advisory_lock_scope(tx).await?;
    let mut lock_ids = ids
        .iter()
        .map(|id| usage_record_commit_lock_id(id, scope))
        .collect::<Vec<_>>();
    lock_ids.sort_unstable();
    lock_ids.dedup();
    sqlx::query(
        r#"
        SELECT pg_advisory_xact_lock(lock_id)
        FROM unnest($1::bigint[]) AS locks(lock_id)
        ORDER BY lock_id
        "#,
    )
    .bind(&lock_ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn acquire_usage_cleanup_commit_guard(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    let lock_id = usage_cleanup_commit_lock_id(tx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(lock_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn try_acquire_usage_cleanup_commit_guard(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<bool> {
    let lock_id = usage_cleanup_commit_lock_id(tx).await?;
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(lock_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(Into::into)
}

pub(super) fn is_postgres_cleanup_retryable_timeout_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string();
        let is_retryable_code = cause
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(|database_error| database_error.code())
            .is_some_and(|code| matches!(code.as_ref(), "55P03" | "57014"));
        is_retryable_code
            || message.contains("lock timeout")
            || message.contains("canceling statement due to lock timeout")
            || message.contains("statement timeout")
            || message.contains("canceling statement due to statement timeout")
    })
}

pub(super) fn usage_cleanup_job_from_row(row: PgRow) -> anyhow::Result<UsageCleanupJobRow> {
    let optional_u64 = |column: &str| -> anyhow::Result<Option<u64>> {
        let value: Option<i64> = row.try_get(column)?;
        Ok(value.map(|value| value.max(0) as u64))
    };
    let nonnegative_int = |column: &str| -> anyhow::Result<usize> {
        let value: i32 = row.try_get(column)?;
        Ok(value.max(0) as usize)
    };
    Ok(UsageCleanupJobRow {
        job_id: row.try_get("job_id")?,
        mode: row.try_get("mode")?,
        include_summary: row.try_get("include_summary")?,
        cutoff_at: row.try_get("cutoff_at")?,
        batch_size: nonnegative_int("batch_size")?,
        max_batches: nonnegative_int("max_batches")?,
        max_rows: optional_u64("max_rows")?,
        pause_ms_between_batches: row_i64_to_u64(&row, "pause_ms_between_batches")?,
        status: row.try_get("status")?,
        phase: row.try_get("phase")?,
        matched_rows: optional_u64("matched_rows")?,
        remaining_rows: optional_u64("remaining_rows")?,
        processed_rows: row_i64_to_u64(&row, "processed_rows")?,
        last_batch_rows: row_i64_to_u64(&row, "last_batch_rows")?,
        batches: nonnegative_int("batches")?,
        cancel_requested: row.try_get("cancel_requested")?,
        stop_reason: row.try_get("stop_reason")?,
        last_error: row.try_get("last_error")?,
        redis_deleted_keys: row_i64_to_u64(&row, "redis_deleted_keys")? as usize,
        redis_delete_commands: row_i64_to_u64(&row, "redis_delete_commands")? as usize,
        redis_max_command_keys: nonnegative_int("redis_max_command_keys")?,
        redis_scan_passes: nonnegative_int("redis_scan_passes")?,
        redis_used_del_fallback: row.try_get("redis_used_del_fallback")?,
        redis_pass_limit_reached: row.try_get("redis_pass_limit_reached")?,
        started_at: row.try_get("started_at")?,
        updated_at: row.try_get("updated_at")?,
        finished_at: row.try_get("finished_at")?,
        lease_until: row.try_get("lease_until")?,
    })
}
