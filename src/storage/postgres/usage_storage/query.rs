use super::*;
pub(in crate::storage::postgres) async fn require_structured_usage_backfill(
    tx: &mut Transaction<'_, Postgres>,
    platform: Option<Platform>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> anyhow::Result<()> {
    let pending: bool = if let Some(platform) = platform {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM usage_records WHERE structured_version=0
             AND deleted_at IS NULL AND platform=$1 AND created_at >= $2 AND created_at < $3)",
        )
        .bind(platform.as_str())
        .bind(from)
        .bind(to)
        .fetch_one(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM usage_records WHERE structured_version=0
             AND deleted_at IS NULL AND created_at >= $1 AND created_at < $2)",
        )
        .bind(from)
        .bind(to)
        .fetch_one(&mut **tx)
        .await?
    };
    if pending {
        anyhow::bail!(
            "所查询时间范围仍有未回填的用量记录，请先运行 PostgreSQL 用量结构化回填维护任务"
        );
    }
    Ok(())
}
