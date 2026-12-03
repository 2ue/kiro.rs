//! 调度职责：coordination。

use super::*;

pub(super) const ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) const ACCOUNT_COORDINATOR_RECOVERY_GRACE_SECS: u64 = 35;

pub(super) const ACCOUNT_COORDINATOR_RUN_ID_PROBE_INTERVAL_SECS: u64 = 5;

pub(super) const ACCOUNT_COORDINATOR_RUNTIME_CONFIG_ID: &str = "account_redis_coordination_epoch";

const ACCOUNT_COORDINATOR_POSTGRES_LOCK_ID: i64 = 0x4b49_524f_4558_5450;

/// 一次 epoch 对齐（PG 事务锁 + Redis 安装）允许的总时长。超时后事务随 future 一起丢弃并回滚，
/// 事务级 advisory lock 随之释放，不会像会话锁那样跟着连接泄漏回池。
const ACCOUNT_COORDINATOR_RECONCILE_TIMEOUT: Duration = Duration::from_secs(10);

/// 等待其它实例释放 epoch 对齐锁的上限；拿不到就本轮放弃，调度走 CoordinatorUnavailable 分支。
const ACCOUNT_COORDINATOR_POSTGRES_LOCK_TIMEOUT: Duration = Duration::from_secs(2);

const ACCOUNT_COORDINATOR_POSTGRES_STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) const ACCOUNT_LOCAL_MUTATION_DISPATCH_TRUST_TTL: Duration = Duration::from_secs(30);

/// 协调路径上的单次 Redis 调用：统一套 `ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT`，
/// 超时与错误都作为普通错误返回，由调用方决定是否标记需要重新探测。
async fn account_coordinator_redis_call<T>(
    operation: &'static str,
    future: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    match timeout(ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_) => anyhow::bail!(
            "{operation} timed out after {}ms",
            ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT.as_millis()
        ),
    }
}

fn account_coordination_monotonic_ms() -> u64 {
    static STARTED_AT: OnceLock<Instant> = OnceLock::new();
    STARTED_AT
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

impl DispatchManager {
    #[cfg(test)]
    pub(super) fn with_coordinator_recovery_grace(mut self, recovery_grace: Duration) -> Self {
        self.coordinator_recovery_grace = recovery_grace.max(Duration::from_millis(1));
        self
    }

    pub(super) fn mark_account_coordinator_probe_required(&self) {
        self.coordinator_probe_required
            .store(true, Ordering::Release);
        self.coordinator_next_probe_ms.store(0, Ordering::Release);
    }

    pub(super) fn local_mutation_dispatch_trusted(&self, pool: &Account) -> bool {
        let now = Instant::now();
        let mut trust = self.local_mutation_dispatch_trust.lock();
        trust.retain(|_, expires_at| *expires_at > now);
        trust
            .get(&(pool.id, pool.revision))
            .is_some_and(|expires_at| *expires_at > now)
    }

    pub(super) async fn account_coordination_epoch(&self) -> anyhow::Result<String> {
        let now_ms = account_coordination_monotonic_ms();
        let cached_epoch = self.coordinator_epoch.lock().clone();
        if let Some(epoch) = cached_epoch.filter(|_| {
            !self.coordinator_probe_required.load(Ordering::Acquire)
                && now_ms < self.coordinator_next_probe_ms.load(Ordering::Acquire)
        }) {
            return Ok(epoch);
        }
        let _local_lock = self.coordinator_reconcile_lock.lock().await;
        let now_ms = account_coordination_monotonic_ms();
        let probe_required = self.coordinator_probe_required.load(Ordering::Acquire);
        let cached_epoch = self.coordinator_epoch.lock().clone();
        let cached_run_id = self.coordinator_run_id.lock().clone();
        if let Some(epoch) = cached_epoch.clone().filter(|_| {
            !probe_required && now_ms < self.coordinator_next_probe_ms.load(Ordering::Acquire)
        }) {
            return Ok(epoch);
        }

        // 持有本地对齐锁期间的每一次 Redis 往返都必须有上限：Redis 变慢时这里不能把
        // 所有等 epoch 的调度请求一起挂住。
        let current_run_id =
            account_coordinator_redis_call("Redis INFO run_id", self.redis.account_redis_run_id())
                .await?;
        match (cached_epoch.as_ref(), cached_run_id.as_ref()) {
            (Some(epoch), Some(run_id)) if *run_id == current_run_id => {
                if !probe_required {
                    self.record_account_coordinator_probe(&current_run_id, epoch);
                    return Ok(epoch.clone());
                }
                match account_coordinator_redis_call(
                    "Redis coordinator guard probe",
                    self.redis.account_coordinator_guard_state_for_epoch(epoch),
                )
                .await?
                {
                    AccountCoordinatorGuardState::Ready { .. }
                    | AccountCoordinatorGuardState::Recovering { .. } => {
                        self.record_account_coordinator_probe(&current_run_id, epoch);
                        return Ok(epoch.clone());
                    }
                    AccountCoordinatorGuardState::EpochMismatch { .. } => {}
                }
            }
            _ => {}
        }

        self.reconcile_account_coordinator_guard(current_run_id)
            .await
    }

    pub(super) fn record_account_coordinator_probe(&self, run_id: &str, epoch: &str) {
        *self.coordinator_run_id.lock() = Some(run_id.to_string());
        *self.coordinator_epoch.lock() = Some(epoch.to_string());
        self.coordinator_probe_required
            .store(false, Ordering::Release);
        self.coordinator_next_probe_ms.store(
            account_coordination_monotonic_ms().saturating_add(
                Duration::from_secs(ACCOUNT_COORDINATOR_RUN_ID_PROBE_INTERVAL_SECS).as_millis()
                    as u64,
            ),
            Ordering::Release,
        );
    }

    pub(super) async fn reconcile_account_coordinator_guard(
        &self,
        current_run_id: String,
    ) -> anyhow::Result<String> {
        match timeout(
            ACCOUNT_COORDINATOR_RECONCILE_TIMEOUT,
            self.reconcile_account_coordinator_guard_in_transaction(current_run_id),
        )
        .await
        {
            Ok(Ok((run_id, epoch))) => {
                self.record_account_coordinator_probe(&run_id, &epoch);
                Ok(epoch)
            }
            Ok(Err(err)) => {
                self.mark_account_coordinator_probe_required();
                Err(err)
            }
            Err(_) => {
                self.mark_account_coordinator_probe_required();
                anyhow::bail!(
                    "account coordinator epoch reconcile timed out after {}s",
                    ACCOUNT_COORDINATOR_RECONCILE_TIMEOUT.as_secs()
                )
            }
        }
    }

    /// 在一个带 `lock_timeout` / `statement_timeout` 的事务里完成 epoch 对齐。
    /// 用 `pg_advisory_xact_lock` 而不是会话级锁：外层超时把这个 future 连同事务一起丢弃时，
    /// 连接回池前会回滚，锁随事务释放；会话级锁在这种情况下会一直挂在连接上，
    /// 后续所有实例的对齐最长要等到该连接被回收。
    pub(super) async fn reconcile_account_coordinator_guard_in_transaction(
        &self,
        _probe_run_id: String,
    ) -> anyhow::Result<(String, String)> {
        let mut tx = timeout(
            ACCOUNT_SELECTION_POSTGRES_TIMEOUT,
            self.postgres.pool().begin(),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "acquiring a PostgreSQL connection for coordinator reconcile timed out after {}ms",
                ACCOUNT_SELECTION_POSTGRES_TIMEOUT.as_millis()
            )
        })??;
        sqlx::query(&format!(
            "SET LOCAL lock_timeout = '{}ms'",
            ACCOUNT_COORDINATOR_POSTGRES_LOCK_TIMEOUT.as_millis()
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!(
            "SET LOCAL statement_timeout = '{}ms'",
            ACCOUNT_COORDINATOR_POSTGRES_STATEMENT_TIMEOUT.as_millis()
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(ACCOUNT_COORDINATOR_POSTGRES_LOCK_ID)
            .execute(&mut *tx)
            .await?;

        // 拿到锁后重新读 run_id：探测时读到的值在等锁期间可能已经因 Redis 重启失效。
        let current_run_id =
            account_coordinator_redis_call("Redis INFO run_id", self.redis.account_redis_run_id())
                .await?;
        let existing: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT config FROM runtime_config WHERE id = $1")
                .bind(ACCOUNT_COORDINATOR_RUNTIME_CONFIG_ID)
                .fetch_optional(&mut *tx)
                .await?;
        let existing_run_id = existing
            .as_ref()
            .and_then(|value| value.get("redisRunId"))
            .and_then(serde_json::Value::as_str);
        let existing_epoch = existing
            .as_ref()
            .and_then(|value| value.get("coordinationEpoch"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty());

        let existing_epoch =
            existing_epoch.filter(|_| existing_run_id == Some(current_run_id.as_str()));
        if let Some(epoch) = existing_epoch {
            match account_coordinator_redis_call(
                "Redis coordinator guard probe",
                self.redis.account_coordinator_guard_state_for_epoch(epoch),
            )
            .await?
            {
                AccountCoordinatorGuardState::Ready { .. }
                | AccountCoordinatorGuardState::Recovering { .. } => {
                    let epoch = epoch.to_string();
                    tx.commit().await?;
                    return Ok((current_run_id, epoch));
                }
                AccountCoordinatorGuardState::EpochMismatch { .. } => {}
            }
        }

        let recovery_required = existing.is_some();
        let coordination_epoch = uuid::Uuid::new_v4().to_string();
        let coordination_record = json!({
            "redisRunId": current_run_id,
            "coordinationEpoch": coordination_epoch,
        });
        sqlx::query(
            r#"
            INSERT INTO runtime_config (id, config, updated_at)
            VALUES ($1, $2, now())
            ON CONFLICT (id) DO UPDATE
            SET config = EXCLUDED.config,
                version = runtime_config.version + 1,
                updated_at = now()
            "#,
        )
        .bind(ACCOUNT_COORDINATOR_RUNTIME_CONFIG_ID)
        .bind(coordination_record)
        .execute(&mut *tx)
        .await?;
        account_coordinator_redis_call(
            "Redis coordinator guard install",
            self.redis.install_account_coordinator_guard(
                &coordination_epoch,
                if recovery_required {
                    self.coordinator_recovery_grace
                } else {
                    Duration::ZERO
                },
            ),
        )
        .await?;
        let confirmed_run_id =
            account_coordinator_redis_call("Redis INFO run_id", self.redis.account_redis_run_id())
                .await?;
        if confirmed_run_id != current_run_id {
            anyhow::bail!("Redis restarted while account coordinator epoch was installed");
        }
        tx.commit().await?;
        Ok((current_run_id, coordination_epoch))
    }
}
