use super::*;

impl PostgresUsageStore {
    pub async fn backfill_structured_usage(&self, batch_size: usize) -> anyhow::Result<u64> {
        let batch_size = batch_size.clamp(1, 1_000);
        let mut total = 0_u64;
        loop {
            let mut tx = self.store.pool().begin().await?;
            acquire_usage_writer_commit_guard(&mut tx).await?;
            let rows = sqlx::query(
                "SELECT id, platform, data FROM usage_records
                 WHERE structured_version=0 ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED",
            )
            .bind(usize_to_i64(batch_size))
            .fetch_all(&mut *tx)
            .await?;
            if rows.is_empty() {
                tx.commit().await?;
                break;
            }
            let mut records = Vec::with_capacity(rows.len());
            let mut with_platform = Vec::new();
            for row in &rows {
                let id: String = row.try_get("id")?;
                let data: Option<serde_json::Value> = row.try_get("data")?;
                let data = data.ok_or_else(|| {
                    anyhow::anyhow!("用量记录 {id} 缺少旧载荷且尚未结构化，无法安全回填")
                })?;
                if data.get("platform").is_some() {
                    with_platform.push(id.clone());
                }
                let mut record: UsageRecord = serde_json::from_value(data)
                    .map_err(|error| anyhow::anyhow!("用量记录 {id} 结构化回填失败: {error}"))?;
                anyhow::ensure!(record.id == id, "用量记录 {id} 与旧载荷中的请求 ID 不匹配");
                let platform: String = row.try_get("platform")?;
                record.platform = Platform::parse(&platform)
                    .ok_or_else(|| anyhow::anyhow!("用量记录 {id} 的平台无效: {platform}"))?;
                super::usage_write::apply_usage_record_legacy_cost_compatibility(&mut record);
                records.push(record);
            }
            write_details(&mut tx, &records, &[]).await?;
            backfill_batch(&mut tx, &records, &with_platform).await?;
            total += records.len() as u64;
            tx.commit().await?;
        }
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM usage_records WHERE structured_version=0)",
        )
        .fetch_one(self.store.pool())
        .await?;
        if pending {
            anyhow::bail!("部分用量记录仍被并发事务锁定，请再次运行结构化回填维护任务");
        }
        Ok(total)
    }

    pub async fn create_structured_usage_indexes_concurrently(&self) -> anyhow::Result<()> {
        self.store.create_usage_indexes_concurrently().await
    }
}
