use super::*;
use crate::kiro::provider::model_diagnostics::ModelAccessReport;

const EVENT: &str = "model_access_diagnostics";

impl AdminService {
    pub async fn get_model_access_diagnostics(
        &self,
        id: u64,
    ) -> Result<Option<ModelAccessReport>, AdminServiceError> {
        let credential = self
            .postgres_store
            .load_credential(id)
            .await
            .map_err(|_| AdminServiceError::InternalError("读取账号失败".into()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        let value = self
            .postgres_store
            .latest_credential_event_detail(id, EVENT)
            .await
            .map_err(|_| AdminServiceError::InternalError("读取目录诊断失败".into()))?;
        let mut report: Option<ModelAccessReport> =
            value
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| AdminServiceError::InternalError("目录诊断格式无效".into()))?;
        if let Some(report) = &mut report {
            report.credential_changed = report.credential_revision != credential.storage_revision;
        }
        Ok(report)
    }

    pub async fn run_model_access_diagnostics(
        &self,
        id: u64,
    ) -> Result<ModelAccessReport, AdminServiceError> {
        self.get_model_access_diagnostics(id).await?;
        let redis = self
            .token_manager
            .refusal_discovery_redis()
            .ok_or_else(|| AdminServiceError::Conflict("目录诊断协调服务不可用".into()))?;
        let token = uuid::Uuid::new_v4().to_string();
        let account_key = format!("model_diagnostics:account:{id}");
        let admitted = tokio::time::timeout(
            StdDuration::from_secs(2),
            redis.set_nx_ex(&account_key, &token, 60),
        )
        .await;
        if !matches!(admitted, Ok(Ok(true))) {
            return Err(AdminServiceError::Conflict(
                "诊断进行中或冷却中，请在 60 秒后重试".into(),
            ));
        }
        // The owned task finishes persistence and releases the global slot even after HTTP disconnect.
        let provider = self.kiro_provider.clone();
        let store = self.postgres_store.clone();
        tokio::spawn(async move {
            let admission = tokio::time::timeout(StdDuration::from_secs(2), async {
                for index in 0..2 {
                    let key = format!("model_diagnostics:slot:{index}");
                    if redis.set_nx_ex(&key, &token, 55).await? {
                        return Ok::<_, anyhow::Error>(Some(key));
                    }
                }
                Ok(None)
            })
            .await;
            let Ok(Ok(Some(slot))) = admission else {
                let _ = tokio::time::timeout(
                    StdDuration::from_secs(2),
                    redis.release_lock(&account_key, &token),
                )
                .await;
                return Err(AdminServiceError::Conflict(
                    "目录诊断繁忙，请稍后重试".into(),
                ));
            };
            let result = tokio::time::timeout(StdDuration::from_secs(45), async {
                let mut report = provider.diagnose_model_access(id).await.map_err(|_| {
                    AdminServiceError::UpstreamError(
                        "目录诊断未完成：身份准备失败或辅助请求繁忙".into(),
                    )
                })?;
                let previous: Option<ModelAccessReport> = store
                    .latest_credential_event_detail(id, EVENT)
                    .await
                    .map_err(|_| AdminServiceError::InternalError("读取历史目录失败".into()))?
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|_| AdminServiceError::InternalError("历史目录格式无效".into()))?;
                report.retain_last_success(previous.as_ref());
                let current = store
                    .load_credential(id)
                    .await
                    .map_err(|_| AdminServiceError::InternalError("读取账号失败".into()))?
                    .ok_or(AdminServiceError::NotFound { id })?;
                report.credential_changed = current.storage_revision != report.credential_revision;
                store
                    .record_credential_event(
                        Some(id),
                        EVENT,
                        None,
                        serde_json::to_value(&report).map_err(|_| {
                            AdminServiceError::InternalError("序列化目录诊断失败".into())
                        })?,
                    )
                    .await
                    .map_err(|_| AdminServiceError::InternalError("保存目录诊断失败".into()))?;
                Ok(report)
            })
            .await
            .unwrap_or_else(|_| {
                Err(AdminServiceError::UpstreamError(
                    "目录诊断超时，历史结果保留".into(),
                ))
            });
            let _ =
                tokio::time::timeout(StdDuration::from_secs(2), redis.release_lock(slot, &token))
                    .await;
            result
        })
        .await
        .map_err(|_| AdminServiceError::InternalError("目录诊断任务未完成".into()))?
    }
}
