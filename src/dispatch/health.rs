//! 调度职责：health。

use super::*;

const ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT: Duration = Duration::from_millis(500);

const ACCOUNT_AUTO_DISABLE_POSTGRES_TIMEOUT: Duration = Duration::from_millis(500);

const ACCOUNT_AUTO_DISABLE_TRANSITION_CLAIM_TTL_SECS: usize = 5;

const ACCOUNT_SUCCESS_RESET_COALESCE_WINDOW: Duration = Duration::from_secs(1);

const ACCOUNT_SUCCESS_RESET_REDIS_TIMEOUT: Duration = Duration::from_millis(500);

/// Cooldown markers are written on the failover path, between one account failing and the
/// next being tried. They are a ranking hint, not a correctness requirement, so a slow Redis
/// must not hold the request: give up after this and move on to the next account.
pub(super) const ACCOUNT_COOLDOWN_REDIS_TIMEOUT: Duration = Duration::from_millis(500);

/// 质量样本写入超时。质量数据是调度优化项，写入慢时直接放弃本次样本，
/// 绝不允许拖住后台任务或影响主请求。
const ACCOUNT_QUALITY_SAMPLE_REDIS_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) const ACCOUNT_QUALITY_SAMPLE_MAX_TASKS: usize = 32;

pub(super) const ACCOUNT_SUCCESS_RESET_MAX_TASKS: usize = 64;

const ACCOUNT_SUCCESS_RESET_MAX_TRACKED_POOLS: usize = 4_096;

pub(super) const ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS: usize = 30;

pub(super) const ACCOUNT_AUTO_DISABLE_REASONS: &[&str] = &[
    "auth_error",
    "security_lock",
    "quota_exhausted",
    "misconfigured_endpoint",
    "channel_disabled",
];

pub(super) fn pool_auto_disable_policy_enabled(
    policy: AutoDisablePolicy,
    config: &AccountsConfig,
) -> bool {
    match policy {
        AutoDisablePolicy::Disabled => false,
        AutoDisablePolicy::Enabled => true,
        AutoDisablePolicy::Inherit => config.auto_disable_enabled,
    }
}

pub(super) fn normalize_account_model_cooldown_key_model(model: &str) -> Option<String> {
    crate::models::id::normalize_model_id(model)
}

pub(super) fn account_model_cooldown_key(pool_id: u64, normalized_model: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(normalized_model.as_bytes());
    let digest = hasher.finalize();
    format!("account:{}:model_cooldown:{:x}", pool_id, digest)
}

pub(super) fn account_cooldown_keys(pool_id: u64, models: &[String]) -> Vec<String> {
    let mut keys = Vec::with_capacity(models.len().saturating_add(1));
    keys.push(format!("account:{}:cooldown", pool_id));
    keys.extend(
        models
            .iter()
            .map(|model| account_model_cooldown_key(pool_id, model)),
    );
    keys
}

pub(super) fn account_transient_failure_key(pool_id: u64) -> String {
    format!("account:{}:transient_failures", pool_id)
}

pub(super) fn account_transient_failure_reason_key(pool_id: u64, reason: &str) -> String {
    let normalized = reason
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect::<String>();
    let reason = if normalized.is_empty() {
        "unknown"
    } else {
        normalized.as_str()
    };
    format!("account:{pool_id}:transient_failures:{reason}")
}

pub(super) fn should_record_account_soft_failure(reason: &str) -> bool {
    !matches!(reason, "model_mapping_miss" | "model_unavailable")
}

#[cfg(test)]
pub(super) fn external_error_affects_pool_quality(err: &AccountError) -> bool {
    external_error_affects_pool_quality_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        err,
    )
}

/// 判断一次账号错误是否应计入该池的被动质量健康度。
///
/// 只有"上游质量相关"的失败才计入。以下两类明确排除：
///
/// 1. **下游请求自身的问题**：请求体非法、工具 schema 非法、输入超长。
///    这类错误换任何账号都会失败，计入健康度会凭空冤枉一个健康账号，
///    并在客户端反复发送坏请求时把整个池打成"不健康"。
/// 2. **模型不支持/映射未命中**：属于路由维度问题，已由模型级冷却处理，
///    不应污染账号的整体质量曲线。
///
/// 慢成功不走这里——它是成功样本，只影响延迟 EWMA，永远不触发错误降权。
pub(super) fn external_error_affects_pool_quality_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    err: &AccountError,
) -> bool {
    external_error_affects_pool_quality_with_classifier(adapter.error_classifier(), err)
}

fn external_error_affects_pool_quality_with_classifier(
    classifier: &dyn crate::platform::errors::UpstreamErrorClassifier,
    err: &AccountError,
) -> bool {
    if classifier.is_client_request_error(err) {
        return false;
    }
    let lower_message = err.message.to_ascii_lowercase();
    // 模型不可用是路由/模型支持问题，不是账号质量问题。这个判定不能只
    // 依赖 cooldown reason：管理员可以关闭模型级 cooldown，此时错误仍然
    // 必须保持质量中性。
    if classifier.model_unavailable(&lower_message)
        || (err.status == Some(StatusCode::NOT_FOUND) && classifier.invalid_model(&lower_message))
    {
        return false;
    }
    // 裸 404（没有冷却也不自动禁用）可能是请求自身引用了不存在的资源，
    // 换号由 retryStatusCodes 处理，不能把高优先级账号拉进观察期。
    if err.status == Some(StatusCode::NOT_FOUND)
        && err.cooldown.is_none()
        && err.auto_disable_reason.is_none()
    {
        return false;
    }
    if let Some(status) = err.status {
        // 400 且可判定为下游请求问题时不计入。
        if status == StatusCode::BAD_REQUEST
            && retry_pipeline::payload_too_long_message(&err.message)
        {
            return false;
        }
    }
    if let Some((_, reason)) = &err.cooldown {
        if !should_record_account_soft_failure(reason) {
            return false;
        }
    }
    true
}

pub(super) fn should_mark_account_hard_cooldown(reason: &str) -> bool {
    matches!(reason, "misconfigured_endpoint")
}

/// 冷却原因的控制台文案；未知原因原样显示。
fn account_cooldown_reason_label(reason: &str) -> &str {
    match reason {
        "rate_limit" | "rate_limited" => "上游限流",
        "overloaded" => "上游过载",
        "upstream_timeout" => "上游超时",
        "model_unavailable" => "模型不可用",
        "misconfigured_endpoint" => "端点配置错误",
        "quota_exhausted" => "额度耗尽",
        "auth_error" => "鉴权失败",
        "server_error" => "上游服务错误",
        other => other,
    }
}

pub(super) fn auto_disable_reason_enabled(config: &AccountsConfig, reason: &str) -> bool {
    match reason {
        "auth_error" => config.auto_disable_on_auth_error,
        "security_lock" => config.auto_disable_on_security_lock,
        "quota_exhausted" => config.auto_disable_on_quota_exhausted,
        "misconfigured_endpoint" => config.auto_disable_on_misconfigured_endpoint,
        "channel_disabled" => config.auto_disable_on_channel_disabled,
        _ => false,
    }
}

impl DispatchManager {
    pub(super) async fn record_account_soft_failure(
        &self,
        pool_id: u64,
        reason: &str,
    ) -> Option<u64> {
        let key = account_transient_failure_key(pool_id);
        match timeout(
            ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT,
            self.redis
                .incr_with_ttl(&key, ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS),
        )
        .await
        {
            Ok(Ok(streak)) => {
                tracing::debug!(
                    pool_id,
                    reason,
                    streak = streak.max(1),
                    window_secs = ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS,
                    "recorded account soft failure for health-aware selection"
                );
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    error = %err,
                    "账号软失败计数写入失败"
                );
            }
            Err(_) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    timeout_ms = ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT.as_millis(),
                    "账号软失败计数写入超时"
                );
            }
        }
        let reason_key = account_transient_failure_reason_key(pool_id, reason);
        let reason_streak = match timeout(
            ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT,
            self.redis
                .incr_with_ttl(&reason_key, ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS),
        )
        .await
        {
            Ok(Ok(streak)) => Some(streak.max(1)),
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    error = %err,
                    "账号按错误原因统计软失败计数写入失败"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    pool_id,
                    reason,
                    timeout_ms = ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT.as_millis(),
                    "账号按错误原因统计软失败计数写入超时"
                );
                None
            }
        };
        self.invalidate_account_runtime_capacity_state();
        self.notify_capacity_state_changed();
        reason_streak
    }

    pub(super) async fn mark_pool_cooldown(
        &self,
        pool_id: u64,
        duration: Duration,
        reason: String,
    ) {
        let until = Utc::now() + chrono::Duration::from_std(duration).unwrap_or_default();
        match timeout(
            ACCOUNT_COOLDOWN_REDIS_TIMEOUT,
            self.redis.set_json(
                format!("account:{}:cooldown", pool_id),
                &json!({ "until": until.to_rfc3339(), "reason": reason }),
                duration.as_secs().max(1) as usize,
            ),
        )
        .await
        {
            Ok(Ok(())) => {
                self.record_cooldown_event(pool_id, &reason, duration, None);
            }
            Ok(Err(err)) => tracing::warn!(pool_id, "写入账号 Redis cooldown 失败: {}", err),
            Err(_) => tracing::warn!(
                pool_id,
                timeout_ms = ACCOUNT_COOLDOWN_REDIS_TIMEOUT.as_millis(),
                "写入账号 Redis cooldown 超时，继续换号"
            ),
        }
        self.invalidate_account_runtime_capacity_state();
        self.notify_capacity_state_changed();
    }

    /// 账号名：优先权威快照里的名字，拿不到就用 `#id`。只读缓存，不触发加载。
    pub(super) fn cached_pool_label(&self, pool_id: u64) -> String {
        let snapshot = self.authoritative_pool_snapshot.lock();
        snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.result.as_ref().ok())
            .and_then(|pools| pools.iter().find(|pool| pool.id == pool_id))
            .map(|pool| pool.name.clone())
            .unwrap_or_else(|| format!("#{pool_id}"))
    }

    pub(super) fn cached_pool_platform(&self, pool_id: u64) -> Option<Platform> {
        self.authoritative_pool_snapshot
            .lock()
            .as_ref()
            .and_then(|snapshot| snapshot.result.as_ref().ok())
            .and_then(|pools| pools.iter().find(|pool| pool.id == pool_id))
            .map(|pool| pool.platform)
    }

    /// 冷却落账号异动审计（进入冷却）。冷却可能很频繁，同账号同原因 60 秒内只记一次。
    pub(super) fn record_cooldown_event(
        &self,
        pool_id: u64,
        reason: &str,
        duration: Duration,
        models: Option<&[String]>,
    ) {
        // 节流键带上模型：同一账号不同模型的冷却分别记，不会被前一个模型的事件吞掉。
        let throttle_key = match models {
            Some(models) if !models.is_empty() => format!("cooldown:{reason}:{}", models.join(",")),
            _ => format!("cooldown:{reason}"),
        };
        if !self.account_event_throttle.should_record_with_window(
            pool_id,
            &throttle_key,
            crate::storage::account_events::ACCOUNT_COOLDOWN_EVENT_THROTTLE_WINDOW,
        ) {
            return;
        }
        let mut detail = json!({
            "reason": reason,
            "durationSecs": duration.as_secs(),
            "untilMs": (Utc::now() + chrono::Duration::from_std(duration).unwrap_or_default())
                .timestamp_millis(),
        });
        if let Some(models) = models {
            detail["models"] = json!(models);
        }
        record_account_event(
            self.postgres.clone(),
            "system-scheduler",
            AccountEvent {
                platform: self.cached_pool_platform(pool_id),
                kind: AccountEventKind::CooldownStarted,
                source: AccountSource::External,
                account_id: pool_id,
                account_label: self.cached_pool_label(pool_id),
                reason: reason.to_string(),
                reason_label: account_cooldown_reason_label(reason).to_string(),
                detail,
            },
        );
    }

    pub(super) async fn mark_pool_model_cooldowns(
        &self,
        pool_id: u64,
        duration: Duration,
        reason: String,
        models: &[String],
    ) {
        if models.is_empty() {
            return;
        }
        let until = Utc::now() + chrono::Duration::from_std(duration).unwrap_or_default();
        let ttl = duration.as_secs().max(1) as usize;
        // One deadline for the whole list: a request may name several models, and a slow Redis
        // must cost the failover at most one timeout, not one per model.
        let deadline = tokio::time::Instant::now() + ACCOUNT_COOLDOWN_REDIS_TIMEOUT;
        let mut written = Vec::with_capacity(models.len());
        for model in models {
            let key = account_model_cooldown_key(pool_id, model);
            match tokio::time::timeout_at(
                deadline,
                self.redis.set_json(
                    key,
                    &json!({
                        "until": until.to_rfc3339(),
                        "reason": reason,
                        "model": model,
                    }),
                    ttl,
                ),
            )
            .await
            {
                Ok(Ok(())) => written.push(model.clone()),
                Ok(Err(err)) => tracing::warn!(
                    pool_id,
                    model = %model,
                    "写入账号模型级 Redis cooldown 失败: {}",
                    err
                ),
                Err(_) => {
                    tracing::warn!(
                        pool_id,
                        model = %model,
                        timeout_ms = ACCOUNT_COOLDOWN_REDIS_TIMEOUT.as_millis(),
                        "写入账号模型级 Redis cooldown 超时，跳过剩余模型并继续换号"
                    );
                    break;
                }
            }
        }
        if !written.is_empty() {
            self.record_cooldown_event(pool_id, &reason, duration, Some(&written));
        }
        self.invalidate_account_runtime_capacity_state();
        self.notify_capacity_state_changed();
    }

    pub async fn clear_pool_cooldowns(&self, pool_id: u64) -> anyhow::Result<usize> {
        let pool_keys = [
            format!("account:{pool_id}:cooldown"),
            account_transient_failure_key(pool_id),
            account_quality_key(pool_id),
        ];
        let pool_deleted = self.redis.del_many(&pool_keys).await?;
        let model_deleted = self
            .redis
            .del_pattern(format!("account:{pool_id}:model_cooldown:*"))
            .await?;
        let reason_deleted = self
            .redis
            .del_pattern(format!("account:{pool_id}:transient_failures:*"))
            .await?;
        self.invalidate_account_runtime_capacity_state();
        self.notify_capacity_state_changed();
        Ok(pool_deleted
            .saturating_add(model_deleted)
            .saturating_add(reason_deleted))
    }

    pub(super) async fn auto_disable_pool_if_configured(
        &self,
        pool: &Account,
        config: &AccountsConfig,
        reason: &str,
        last_error: &str,
    ) {
        if !pool_auto_disable_policy_enabled(pool.auto_disable_policy, config) {
            return;
        }
        if !auto_disable_reason_enabled(config, reason) {
            return;
        }
        let threshold = config.auto_disable_failure_threshold.max(1) as u64;
        let claim = timeout(
            ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT,
            self.redis.claim_account_auto_disable_transition(
                pool.id,
                pool.revision,
                reason,
                threshold,
                config.auto_disable_window_secs.max(1) as usize,
                ACCOUNT_AUTO_DISABLE_TRANSITION_CLAIM_TTL_SECS,
            ),
        )
        .await;
        let (count, claimed) = match claim {
            Ok(Ok(claim)) => claim,
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    reason,
                    error = %err,
                    "账号自动禁用 Redis 计数/claim 失败，跳过 PostgreSQL 变更"
                );
                return;
            }
            Err(_) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    reason,
                    timeout_ms = ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT.as_millis(),
                    "账号自动禁用 Redis 计数/claim 超时，跳过 PostgreSQL 变更"
                );
                return;
            }
        };
        if count < threshold || !claimed {
            return;
        }

        let changed = timeout(
            ACCOUNT_AUTO_DISABLE_POSTGRES_TIMEOUT,
            self.postgres.auto_disable_account_if_unchanged(
                pool.id,
                pool.revision,
                reason,
                last_error,
                config.auto_disable_duration_secs,
            ),
        )
        .await;
        match changed {
            Ok(Ok(true)) => {
                let (kind, reason_label) = account_disable_event(reason);
                record_account_event(
                    self.postgres.clone(),
                    "system-account",
                    AccountEvent {
                        platform: Some(pool.platform),
                        kind,
                        source: AccountSource::External,
                        account_id: pool.id,
                        account_label: pool.name.clone(),
                        reason: reason.to_string(),
                        reason_label: reason_label.to_string(),
                        detail: json!({
                            "baseUrl": pool.base_url,
                            "lastError": last_error.chars().take(500).collect::<String>(),
                            "failureCount": count,
                            "threshold": threshold,
                            "disabledForSecs": config.auto_disable_duration_secs,
                        }),
                    },
                );
                // 在请求失败路径上，通知发布只能占用有限时间；超时也只是其它实例晚几秒
                // 看到禁用状态（它们有自己的探测），不能让这里卡住失败处理。
                match timeout(
                    ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT,
                    self.publish_account_data_changed("auto_disable", Some(pool.id)),
                )
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => tracing::warn!(
                        pool_id = pool.id,
                        pool_revision = pool.revision,
                        error = %err,
                        "自动禁用账号已提交，但跨实例失效通知发布失败"
                    ),
                    Err(_) => tracing::warn!(
                        pool_id = pool.id,
                        pool_revision = pool.revision,
                        timeout_ms = ACCOUNT_AUTO_DISABLE_REDIS_TIMEOUT.as_millis(),
                        "自动禁用账号已提交，但跨实例失效通知发布超时"
                    ),
                }
            }
            Ok(Ok(false)) => {
                tracing::debug!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    reason,
                    "账号自动禁用条件更新未生效，pool revision 已变化或状态已转换"
                );
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    error = %err,
                    "自动禁用账号 PostgreSQL 条件更新失败"
                );
            }
            Err(_) => {
                tracing::warn!(
                    pool_id = pool.id,
                    pool_revision = pool.revision,
                    timeout_ms = ACCOUNT_AUTO_DISABLE_POSTGRES_TIMEOUT.as_millis(),
                    "自动禁用账号 PostgreSQL 条件更新超时"
                );
            }
        }
    }

    pub(super) fn reset_pool_auto_disable_failure_counts(&self, pool_id: u64) {
        let now = Instant::now();
        let mut recent = self.success_reset_recent.lock();
        recent.retain(|_, reset_at| {
            now.saturating_duration_since(*reset_at) < ACCOUNT_SUCCESS_RESET_COALESCE_WINDOW
        });
        if recent.contains_key(&pool_id) {
            return;
        }
        if recent.len() >= ACCOUNT_SUCCESS_RESET_MAX_TRACKED_POOLS {
            tracing::warn!(
                pool_id,
                tracked_pools = recent.len(),
                "账号 success reset 合并索引已达硬上限，跳过本次清理"
            );
            return;
        }
        let Ok(task_permit) = self.success_reset_semaphore.clone().try_acquire_owned() else {
            tracing::warn!(
                pool_id,
                max_tasks = ACCOUNT_SUCCESS_RESET_MAX_TASKS,
                "账号 success reset 后台任务已达硬上限，跳过本次清理"
            );
            return;
        };
        recent.insert(pool_id, now);
        drop(recent);

        let redis = self.redis.clone();
        let keys = ACCOUNT_AUTO_DISABLE_REASONS
            .iter()
            .map(|reason| format!("account:{}:auto_disable_failures:{}", pool_id, reason))
            .collect::<Vec<_>>();
        #[cfg(test)]
        let tasks_in_flight = self.success_reset_tasks_in_flight.clone();
        #[cfg(test)]
        {
            self.success_reset_tasks_started
                .fetch_add(1, Ordering::Relaxed);
            tasks_in_flight.fetch_add(1, Ordering::Relaxed);
        }
        tokio::spawn(async move {
            let result = timeout(ACCOUNT_SUCCESS_RESET_REDIS_TIMEOUT, redis.del_many(&keys)).await;
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => tracing::warn!(
                    pool_id,
                    error = %err,
                    "单命令清理账号 5 个自动禁用失败计数失败"
                ),
                Err(_) => tracing::warn!(
                    pool_id,
                    timeout_ms = ACCOUNT_SUCCESS_RESET_REDIS_TIMEOUT.as_millis(),
                    "单命令清理账号 5 个自动禁用失败计数超时"
                ),
            }
            #[cfg(test)]
            tasks_in_flight.fetch_sub(1, Ordering::Relaxed);
            drop(task_permit);
        });
    }

    /// 记录一次账号被动质量样本。
    ///
    /// 与 `reset_pool_auto_disable_failure_counts` 不同，这里**不做合并**：
    /// 每个请求都是一个独立数据点，合并会直接破坏 EWMA 的统计意义。
    /// 写入是 fire-and-forget 的后台任务，失败只记日志，绝不影响主请求。
    pub(super) fn record_pool_quality_sample(
        &self,
        config: &AccountsConfig,
        pool_id: u64,
        success: bool,
        ttft_ms: Option<u64>,
        latency_ms: Option<u64>,
    ) {
        if !config.quality_aware_scheduling_enabled {
            return;
        }
        let Ok(task_permit) = self.quality_sample_semaphore.clone().try_acquire_owned() else {
            tracing::debug!(
                pool_id,
                max_tasks = ACCOUNT_QUALITY_SAMPLE_MAX_TASKS,
                "账号质量采样后台任务已达上限，丢弃本次样本"
            );
            return;
        };
        let redis = self.redis.clone();
        let postgres = self.postgres.clone();
        let history_throttle = self.quality_history_throttle.clone();
        let alpha = config.quality_ewma_alpha;
        let ttl = Duration::from_secs(config.quality_sample_ttl_secs.max(1));
        let degrade_window = Duration::from_secs(config.degrade_window_secs.max(1));
        tokio::spawn(async move {
            let _task_permit = task_permit;
            let result = timeout(
                ACCOUNT_QUALITY_SAMPLE_REDIS_TIMEOUT,
                redis.record_account_quality_sample_with_window(
                    pool_id,
                    success,
                    ttft_ms,
                    latency_ms,
                    crate::storage::redis::AccountQualitySampleTuning {
                        alpha,
                        ttl,
                        degrade_window,
                    },
                ),
            )
            .await;
            match result {
                Ok(Ok(quality)) => {
                    // 质量分历史：每账号每 60 秒落一行 EWMA 快照，风控页画趋势用。
                    // 写入走尽力而为队列，失败只记日志。
                    if history_throttle.should_record(pool_id, "") {
                        let sample = AccountQualitySampleRow {
                            account_id: pool_id,
                            sampled_at: Utc::now(),
                            recent_error_rate: quality.recent_error_rate,
                            ttft_ewma_ms: quality.ttft_ewma_ms,
                            latency_ewma_ms: quality.latency_ewma_ms,
                            sample_count: quality.sample_count,
                        };
                        spawn_best_effort_storage_task("记录账号质量采样快照", async move {
                            postgres.record_account_quality_sample(&sample).await
                        });
                    }
                }
                Ok(Err(err)) => {
                    tracing::debug!(
                        pool_id,
                        error = %err,
                        "记录账号质量样本失败"
                    );
                }
                Err(_) => {
                    tracing::debug!(pool_id, "记录账号质量样本超时");
                }
            }
        });
    }

    /// 在当前请求已经通过路径和模型准入的整个候选池内计算相对劣化。
    ///
    /// 质量采样是被动的，不能在单个样本写入时拿一个绝对红线决定账号
    /// 是否降级。这里使用同一请求候选集合的中位数作为基线：全体一起慢/报错
    /// 时没有相对落差，不会把整个账号一起打入 probation。
    pub(super) fn schedule_relative_quality_probation(
        &self,
        candidates: &[AccountCandidate],
        config: &AccountsConfig,
    ) {
        if !config.quality_aware_scheduling_enabled || candidates.len() < 2 {
            return;
        }
        let qualified_count = candidates
            .iter()
            .filter(|candidate| {
                candidate
                    .quality
                    .as_ref()
                    .is_some_and(|quality| quality.has_enough_samples(config.quality_min_samples))
            })
            .count();
        if qualified_count < 2 {
            return;
        }
        let baseline =
            AccountQualityBaseline::from_candidates(candidates, config.quality_min_samples);
        let now_ms = account_now_ms();
        for candidate in candidates.iter().cloned() {
            let Some(decision) =
                evaluate_account_degrade_relative(&candidate, &baseline, config, now_ms)
            else {
                continue;
            };
            let AccountDegradeDecision::Probation {
                until_ms,
                level,
                ttl_secs,
                reset_level,
            } = decision
            else {
                continue;
            };
            let Ok(task_permit) = self.quality_sample_semaphore.clone().try_acquire_owned() else {
                tracing::debug!(
                    pool_id = candidate.pool.id,
                    max_tasks = ACCOUNT_QUALITY_SAMPLE_MAX_TASKS,
                    "账号质量 probation 写入任务已达上限，跳过本次标记"
                );
                continue;
            };
            let redis = self.redis.clone();
            let pool_id = candidate.pool.id;
            let pool_name = candidate.pool.name.clone();
            let pool_platform = candidate.pool.platform;
            let postgres = self.postgres.clone();
            let event_throttle = self.account_event_throttle.clone();
            tokio::spawn(async move {
                let _task_permit = task_permit;
                let marked = timeout(
                    ACCOUNT_QUALITY_SAMPLE_REDIS_TIMEOUT,
                    redis.mark_account_probation_with_reset(
                        pool_id,
                        until_ms,
                        level,
                        Duration::from_secs(ttl_secs.max(1)),
                        reset_level,
                    ),
                )
                .await;
                match marked {
                    Ok(Ok(())) => {
                        // 观察期落账号异动审计；同账号 60 秒内只记一次。
                        if event_throttle.should_record(pool_id, "relative_quality") {
                            record_account_event(
                                postgres,
                                "system-scheduler",
                                AccountEvent {
                                    platform: Some(pool_platform),
                                    kind: AccountEventKind::ProbationStarted,
                                    source: AccountSource::External,
                                    account_id: pool_id,
                                    account_label: pool_name,
                                    reason: "relative_quality".to_string(),
                                    reason_label: "相对质量劣化".to_string(),
                                    detail: json!({
                                        "level": level,
                                        "untilMs": until_ms,
                                        "ttlSecs": ttl_secs,
                                        "resetLevel": reset_level,
                                    }),
                                },
                            );
                        }
                    }
                    Ok(Err(err)) => tracing::debug!(
                        pool_id,
                        error = %err,
                        "写入账号相对质量 probation 失败"
                    ),
                    Err(_) => tracing::debug!(pool_id, "写入账号相对质量 probation 超时"),
                }
            });
        }
    }
}

#[cfg(test)]
#[path = "health_g4_effects_tests.rs"]
mod g4_effects_tests;
