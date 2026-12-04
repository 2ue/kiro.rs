use super::*;

pub(super) fn usage_platform_watermark_scope(platform: Platform) -> String {
    format!(
        "{USAGE_SOFT_DELETE_WATERMARK_SCOPE}:platform:{}",
        platform.as_str()
    )
}

impl PostgresUsageStore {
    pub async fn platform_cleanup_watermark(
        &self,
        platform: Platform,
    ) -> anyhow::Result<Option<DateTime<Utc>>> {
        sqlx::query_scalar("SELECT cutoff_at FROM usage_cleanup_watermarks WHERE scope = $1")
            .bind(usage_platform_watermark_scope(platform))
            .fetch_optional(self.store.pool())
            .await
            .map_err(Into::into)
    }

    #[cfg(test)]
    pub async fn advance_platform_cleanup_watermark(
        &self,
        platform: Platform,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<DateTime<Utc>> {
        self.advance_platform_cleanup_watermark_checked(platform, cutoff, false)
            .await
    }

    pub async fn advance_platform_cleanup_watermark_checked(
        &self,
        platform: Platform,
        cutoff: DateTime<Utc>,
        include_summary: bool,
    ) -> anyhow::Result<DateTime<Utc>> {
        let mut tx = self.store.pool().begin().await?;
        configure_usage_cleanup_transaction(&mut tx).await?;
        acquire_usage_cleanup_commit_guard(&mut tx).await?;
        if include_summary {
            validate_summary_cleanup_in_tx(&mut tx, platform).await?;
        }
        let result = sqlx::query_scalar(
            "INSERT INTO usage_cleanup_watermarks(scope, cutoff_at, updated_at)
             VALUES ($1, $2, now()) ON CONFLICT(scope) DO UPDATE
             SET cutoff_at=GREATEST(usage_cleanup_watermarks.cutoff_at, EXCLUDED.cutoff_at), updated_at=now()
             RETURNING cutoff_at",
        )
        .bind(usage_platform_watermark_scope(platform))
        .bind(cutoff)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub async fn preview_platform_cleanup(
        &self,
        platform: Platform,
        cutoff: DateTime<Utc>,
        hard: bool,
    ) -> anyhow::Result<UsageCleanupPreview> {
        let row = sqlx::query(
            "SELECT COUNT(*)::bigint AS matched_rows, MIN(created_at) AS oldest_created_at,
                    MAX(created_at) AS newest_created_at FROM usage_records
             WHERE platform=$1 AND ((deleted_at IS NULL AND created_at<$2)
                OR ($3 AND deleted_at IS NOT NULL AND deleted_at<$2))",
        )
        .bind(platform.as_str())
        .bind(cutoff)
        .bind(hard)
        .fetch_one(self.store.pool())
        .await?;
        Ok(UsageCleanupPreview {
            matched_rows: row.try_get::<i64, _>("matched_rows")?.max(0) as u64,
            oldest_created_at: row.try_get("oldest_created_at")?,
            newest_created_at: row.try_get("newest_created_at")?,
        })
    }

    pub async fn platform_cleanup_has_remaining(
        &self,
        platform: Platform,
        cutoff: DateTime<Utc>,
        hard: bool,
    ) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM usage_records WHERE platform=$1
             AND ((deleted_at IS NULL AND created_at<$2)
                OR ($3 AND deleted_at IS NOT NULL AND deleted_at<$2)))",
        )
        .bind(platform.as_str())
        .bind(cutoff)
        .bind(hard)
        .fetch_one(self.store.pool())
        .await
        .map_err(Into::into)
    }

    #[cfg(test)]
    pub async fn platform_cleanup_batch_preserving_summary(
        &self,
        platform: Platform,
        cutoff: DateTime<Utc>,
        batch_size: usize,
        hard: bool,
    ) -> anyhow::Result<UsageCleanupBatchResult> {
        self.platform_cleanup_batch(platform, cutoff, batch_size, hard, false)
            .await
    }

    pub async fn platform_cleanup_batch(
        &self,
        platform: Platform,
        cutoff: DateTime<Utc>,
        batch_size: usize,
        hard: bool,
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
        if include_summary {
            validate_summary_cleanup_in_tx(&mut tx, platform).await?;
        }
        if !hard {
            sqlx::query("INSERT INTO usage_cleanup_watermarks(scope,cutoff_at,updated_at) VALUES($1,$2,now()) ON CONFLICT(scope) DO UPDATE SET cutoff_at=GREATEST(usage_cleanup_watermarks.cutoff_at,EXCLUDED.cutoff_at),updated_at=now()")
                .bind(usage_platform_watermark_scope(platform)).bind(cutoff).execute(&mut *tx).await?;
        }
        let victims = "WITH victims AS (
            SELECT id FROM usage_records WHERE platform=$1
            AND ((deleted_at IS NULL AND created_at<$2)
                OR ($4 AND deleted_at IS NOT NULL AND deleted_at<$2))
            ORDER BY COALESCE(deleted_at, created_at), id LIMIT $3 FOR UPDATE SKIP LOCKED
        ) ";
        let action = if hard {
            "DELETE FROM usage_records AS u USING victims AS v WHERE u.id=v.id RETURNING u.created_at"
        } else {
            "UPDATE usage_records AS u SET deleted_at=now(), updated_at=now()
             FROM victims AS v WHERE u.id=v.id RETURNING u.created_at"
        };
        let result = sqlx::query(&format!("{victims}{action}"))
            .bind(platform.as_str())
            .bind(cutoff)
            .bind(usize_to_i64(batch_size))
            .bind(hard)
            .fetch_all(&mut *tx)
            .await;
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                let error = anyhow::Error::from(error);
                if is_postgres_cleanup_retryable_timeout_error(&error) {
                    tx.rollback().await?;
                    return Ok(UsageCleanupBatchResult {
                        processed_rows: 0,
                        has_remaining: Some(true),
                    });
                }
                return Err(error);
            }
        };
        let processed_rows = result.len() as u64;
        let detail_boundary =
            result
                .iter()
                .try_fold(cutoff, |boundary, row| -> anyhow::Result<_> {
                    Ok(boundary.max(
                        row.try_get::<DateTime<Utc>, _>("created_at")?
                            + ChronoDuration::microseconds(1),
                    ))
                })?;
        if processed_rows > 0 {
            note_platform_detail_cleanup_in_tx(&mut tx, Some(platform), detail_boundary).await?;
        }
        let has_remaining = if processed_rows < batch_size as u64 {
            Some(
                sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM usage_records WHERE platform=$1
                 AND ((deleted_at IS NULL AND created_at<$2)
                    OR ($3 AND deleted_at IS NOT NULL AND deleted_at<$2)))",
                )
                .bind(platform.as_str())
                .bind(cutoff)
                .bind(hard)
                .fetch_one(&mut *tx)
                .await?,
            )
        } else {
            None
        };
        tx.commit().await?;
        Ok(UsageCleanupBatchResult {
            processed_rows,
            has_remaining,
        })
    }
}
