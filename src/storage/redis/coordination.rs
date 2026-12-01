#[allow(unused_imports)]
use super::*;

pub(super) const DISPATCH_QUEUE_PRUNE_AND_COUNT_SCRIPT: &str = r#"
    local now = redis.call('TIME')
    local now_ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)
    redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now_ms)
    return redis.call('ZCARD', KEYS[1])
"#;

pub(super) const ACCOUNT_PENDING_LEASE_TOMBSTONE_TTL_MILLIS: i64 = 5 * 60 * 1_000;
pub(super) const ACCOUNT_COORDINATOR_EPOCH_KEY: &str = "account:coordinator:coordination_epoch";
pub(super) const ACCOUNT_COORDINATOR_RECOVERY_KEY: &str = "account:coordinator:recovery_until";
pub(super) const ACCOUNT_DATA_GENERATION_KEY: &str = "account:data:generation";
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountCapacityState {
    pub pool_in_flight_requests: u32,
    pub global_in_flight_requests: u32,
}

/// 账号质量采样的调参项。
///
/// 这三个值都来自运行时配置而非单次请求，打包传递可以让采样入口的签名
/// 只保留「这次请求发生了什么」，避免调用点把一串裸标量排错顺序。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AccountQualitySampleTuning {
    /// 失败率/延迟 EWMA 的平滑系数。
    pub alpha: f64,
    /// 质量状态在 Redis 中的存活时长。
    pub ttl: StdDuration,
    /// 劣化判定窗口；`ZERO` 表示不维护独立窗口。
    pub degrade_window: StdDuration,
}

/// 账号被动质量采样状态。
///
/// 全部字段都来自真实用户请求，不做任何主动探测。该状态只在 Redis 中保存
/// 短窗口数据，实例重启或 Redis 清空后重新累积；调度器读取失败时必须退化为
/// 中性值，不得阻塞主请求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountQualityState {
    /// 失败率 EWMA，范围 `0.0..=1.0`。
    pub recent_error_rate: f64,
    /// 首字延迟 EWMA（毫秒）。仅流式请求有值。
    pub ttft_ewma_ms: Option<f64>,
    /// 总耗时 EWMA（毫秒）。
    pub latency_ewma_ms: Option<f64>,
    /// 累计样本数，用于 `quality_min_samples` 门槛判断。
    pub sample_count: u64,
    /// 临时避让到期时间（epoch 毫秒）。
    pub probation_until_ms: Option<i64>,
    /// 连续进入避让的次数，用于指数退避。
    pub probation_level: u32,
    /// 避让到期时间戳（epoch 毫秒），用于恢复爬坡线性衰减。
    pub probation_cleared_at_ms: Option<i64>,
    /// 当前劣化判定窗口内的样本数。
    ///
    /// 该窗口与质量样本 TTL 分离：TTL 决定调度评分数据保留多久，
    /// 窗口只用于判断“失败是否持续发生”，避免很久以前的失败在新一轮
    /// 请求到来时立即触发再次避让。
    pub degrade_window_sample_count: u64,
    /// 当前劣化判定窗口内的失败数。
    pub degrade_window_failure_count: u64,
    /// 当前劣化判定窗口起点（epoch 毫秒）。
    pub degrade_window_started_at_ms: Option<i64>,
}

impl AccountQualityState {
    /// 样本是否足够参与质量评分。
    pub fn has_enough_samples(&self, min_samples: u64) -> bool {
        self.sample_count >= min_samples.max(1)
    }

    /// 当前是否处于临时避让。
    pub fn is_in_probation(&self, now_ms: i64) -> bool {
        self.probation_until_ms
            .is_some_and(|until_ms| until_ms > now_ms)
    }

    /// 恢复爬坡进度：`0.0` 表示刚恢复，`1.0` 表示完全恢复。
    ///
    /// 避让到期后不立刻全量回流，避免高优先级池恢复后瞬间被打满。
    pub fn recovery_progress(&self, now_ms: i64, ramp_ms: i64) -> f64 {
        if ramp_ms <= 0 || self.is_in_probation(now_ms) {
            return 1.0;
        }
        match self.probation_cleared_at_ms {
            Some(cleared_at_ms) => {
                let elapsed = now_ms.saturating_sub(cleared_at_ms);
                if elapsed >= ramp_ms {
                    1.0
                } else {
                    (elapsed as f64 / ramp_ms as f64).clamp(0.0, 1.0)
                }
            }
            None => 1.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountCoordinatorSnapshot {
    pub capacity: AccountCapacityState,
    pub cooldown_values: Vec<Option<String>>,
    pub cooldown_ttls: Vec<Option<StdDuration>>,
    pub transient_failure_streak: u32,
    pub transient_failure_ttl: Option<StdDuration>,
    /// 被动质量采样状态；Redis 中无记录或解析失败时为 `None`（中性值）。
    pub quality: Option<AccountQualityState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCoordinatorSnapshotRequest {
    pub pool_id: u64,
    pub cooldown_keys: Vec<String>,
    pub transient_failure_key: String,
    /// 质量状态键；为空表示本次不读取质量数据（例如测试或诊断调用）。
    pub quality_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountLeaseAcquireResult {
    Acquired {
        lease_id: String,
        pool_in_flight_requests: u32,
        global_in_flight_requests: u32,
    },
    Released,
    PoolCooldown {
        remaining: Option<StdDuration>,
    },
    ModelCooldown {
        remaining: Option<StdDuration>,
    },
    PoolCapacityFull {
        in_flight_requests: u32,
    },
    GlobalCapacityFull {
        in_flight_requests: u32,
    },
    CoordinatorEpochMismatch {
        coordination_epoch: String,
    },
    CoordinatorRecovering {
        coordination_epoch: String,
        remaining: StdDuration,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLeaseReleaseRequest {
    pub pool_id: u64,
    pub lease_id: String,
    pub pending: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccountLeaseReleaseResult {
    pub completed: bool,
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountCoordinatorGuardState {
    Ready {
        coordination_epoch: String,
    },
    EpochMismatch {
        coordination_epoch: String,
    },
    Recovering {
        coordination_epoch: String,
        remaining: StdDuration,
    },
}

#[derive(Debug, Clone)]
pub struct AccountCoordinatorGuardError {
    pub state: AccountCoordinatorGuardState,
}

impl std::fmt::Display for AccountCoordinatorGuardError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.state {
            AccountCoordinatorGuardState::Ready { .. } => {
                formatter.write_str("account coordinator guard is ready")
            }
            AccountCoordinatorGuardState::EpochMismatch { .. } => {
                formatter.write_str("account coordinator Redis epoch requires reconciliation")
            }
            AccountCoordinatorGuardState::Recovering { remaining, .. } => write!(
                formatter,
                "account coordinator is recovering for {}ms",
                remaining.as_millis().max(1)
            ),
        }
    }
}

impl std::error::Error for AccountCoordinatorGuardError {}

pub(super) const DISPATCH_QUEUE_ADMIT_SCRIPT: &str = r#"
    local max_queued = tonumber(ARGV[1])
    local ttl_ms = tonumber(ARGV[2]) * 1000
    local lease_id = ARGV[3]
    local now = redis.call('TIME')
    local now_ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)

    redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now_ms)
    if redis.call('ZSCORE', KEYS[1], lease_id) then
        return 1
    end

    local count = redis.call('ZCARD', KEYS[1])
    if max_queued > 0 and count >= max_queued then
        return 0
    end

    local expires_at_ms = now_ms + ttl_ms
    redis.call('ZADD', KEYS[1], expires_at_ms, lease_id)
    local latest = redis.call('ZREVRANGE', KEYS[1], 0, 0, 'WITHSCORES')
    if latest[2] then
        redis.call('PEXPIREAT', KEYS[1], math.ceil(tonumber(latest[2])))
    end
    return 1
"#;
pub(super) const DISPATCH_QUEUE_RELEASE_SCRIPT: &str = r#"
    local removed = redis.call('ZREM', KEYS[1], ARGV[1])
    if redis.call('ZCARD', KEYS[1]) == 0 then
        redis.call('DEL', KEYS[1])
    end
    return removed
"#;
pub(super) const DISPATCH_QUEUE_RENEW_SCRIPT: &str = r#"
    local ttl_ms = tonumber(ARGV[1]) * 1000
    local lease_id = ARGV[2]
    local now = redis.call('TIME')
    local now_ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)

    redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now_ms)
    if not redis.call('ZSCORE', KEYS[1], lease_id) then
        return 0
    end

    local expires_at_ms = now_ms + ttl_ms
    redis.call('ZADD', KEYS[1], 'XX', expires_at_ms, lease_id)
    local latest = redis.call('ZREVRANGE', KEYS[1], 0, 0, 'WITHSCORES')
    if latest[2] then
        redis.call('PEXPIREAT', KEYS[1], math.ceil(tonumber(latest[2])))
    end
    return 1
"#;

impl RedisStore {
    pub async fn account_dispatch_queue_size(&self) -> anyhow::Result<u32> {
        let mut manager = self.scheduler_capacity_manager();
        let count: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_PRUNE_AND_COUNT_SCRIPT)
            .arg(1)
            .arg(self.key(account_global_queue_key()))
            .query_async(&mut manager)
            .await?;
        Ok(count.max(0) as u32)
    }

    #[cfg(test)]
    pub async fn record_account_quality_sample(
        &self,
        pool_id: u64,
        success: bool,
        ttft_ms: Option<u64>,
        latency_ms: Option<u64>,
        alpha: f64,
        ttl: StdDuration,
    ) -> anyhow::Result<AccountQualityState> {
        self.record_account_quality_sample_with_window(
            pool_id,
            success,
            ttft_ms,
            latency_ms,
            AccountQualitySampleTuning {
                alpha,
                ttl,
                degrade_window: StdDuration::ZERO,
            },
        )
        .await
    }

    #[cfg(test)]
    pub fn account_hot_path_round_trips(&self) -> u64 {
        self.account_hot_path_round_trips.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn reset_account_hot_path_round_trips(&self) {
        self.account_hot_path_round_trips
            .store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub async fn account_coordinator_snapshot(
        &self,
        pool_id: u64,
        max_age: Option<StdDuration>,
        cooldown_keys: &[String],
        coordination_epoch: &str,
    ) -> anyhow::Result<AccountCoordinatorSnapshot> {
        let mut snapshots = self
            .account_coordinator_snapshots(
                &[AccountCoordinatorSnapshotRequest {
                    pool_id,
                    cooldown_keys: cooldown_keys.to_vec(),
                    transient_failure_key: format!("account:{pool_id}:transient_failures"),
                    // 单池路径只用于测试与诊断；调度热路径统一走批量接口，
                    // 质量数据在那里读取。
                    quality_key: None,
                }],
                max_age,
                coordination_epoch,
            )
            .await?;
        snapshots
            .pop()
            .ok_or_else(|| anyhow::anyhow!("Redis returned no account coordinator snapshot"))
    }

    #[cfg(test)]
    pub fn key_prefix_for_test(&self) -> String {
        self.key_prefix.clone()
    }

    #[cfg(test)]
    pub async fn set_external_release_wrongtype_for_test(
        &self,
        pool_id: u64,
        poisoned: bool,
    ) -> anyhow::Result<()> {
        let key = self.key(&account_in_flight_keys(pool_id).last_seen);
        let mut manager = self.scheduler_capacity_manager();
        if poisoned {
            redis::cmd("SET")
                .arg(key)
                .arg("wrongtype")
                .query_async::<()>(&mut manager)
                .await?;
        } else {
            redis::cmd("DEL")
                .arg(key)
                .query_async::<()>(&mut manager)
                .await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub async fn release_account_confirmed_lease(
        &self,
        pool_id: u64,
        lease_id: &str,
    ) -> anyhow::Result<bool> {
        let result = self
            .release_account_leases_batch(&[AccountLeaseReleaseRequest {
                pool_id,
                lease_id: lease_id.to_string(),
                pending: false,
            }])
            .await?;
        Ok(result.first().is_some_and(|result| result.removed))
    }

    pub(super) fn scheduler_capacity_manager(&self) -> ConnectionManager {
        self.scheduler_capacity_manager.clone()
    }

    pub(super) fn quality_sample_manager(&self) -> ConnectionManager {
        self.quality_sample_manager.clone()
    }

    /// Counts an auto-disable failure and elects at most one worker for the
    /// pool revision that crossed the configured threshold.
    pub async fn claim_account_auto_disable_transition(
        &self,
        pool_id: u64,
        pool_revision: u64,
        reason: &str,
        threshold: u64,
        window_secs: usize,
        claim_ttl_secs: usize,
    ) -> anyhow::Result<(u64, bool)> {
        let counter_key = format!("account:{}:auto_disable_failures:{}", pool_id, reason);
        let claim_key = format!(
            "account:{}:auto_disable_transition:{}:{}",
            pool_id, pool_revision, reason
        );
        let script = r#"
            local count = redis.call('INCR', KEYS[1])
            local ttl = redis.call('TTL', KEYS[1])
            if count == 1 or ttl < 0 then
                redis.call('EXPIRE', KEYS[1], ARGV[1])
            end
            if count < tonumber(ARGV[2]) then
                return {count, 0}
            end
            local claimed = redis.call('SET', KEYS[2], ARGV[3], 'NX', 'EX', ARGV[4])
            if claimed then
                return {count, 1}
            end
            return {count, 0}
        "#;
        let mut manager = self.manager.clone();
        let result: Vec<i64> = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(self.key(counter_key))
            .arg(self.key(claim_key))
            .arg(window_secs.max(1))
            .arg(threshold.max(1))
            .arg(uuid::Uuid::new_v4().to_string())
            .arg(claim_ttl_secs.max(1))
            .query_async(&mut manager)
            .await?;
        let count = result
            .first()
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Redis 未返回账号自动禁用失败计数"))?
            .max(0) as u64;
        let claimed = result
            .get(1)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Redis 未返回账号自动禁用 transition claim"))?
            != 0;
        Ok((count, claimed))
    }

    /// Account coordination uses atomic multi-key Lua scripts and is
    /// intentionally supported only on standalone Redis. Redis Cluster would
    /// require a shared hash tag and a cluster-aware client, neither of which
    /// is part of the current storage contract.
    pub async fn account_redis_run_id(&self) -> anyhow::Result<String> {
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.account_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let (server_info, cluster_info): (String, String) = redis::pipe()
            .cmd("INFO")
            .arg("server")
            .cmd("INFO")
            .arg("cluster")
            .query_async(&mut manager)
            .await?;
        let cluster_enabled = cluster_info.lines().any(|line| {
            line.trim_end_matches('\r')
                .split_once(':')
                .is_some_and(|(key, value)| key == "cluster_enabled" && value.trim() == "1")
        });
        if cluster_enabled {
            anyhow::bail!(
                "account coordination supports standalone Redis only; Redis Cluster is not supported"
            );
        }
        server_info
            .lines()
            .find_map(|line| {
                line.trim_end_matches('\r')
                    .split_once(':')
                    .filter(|(key, _)| *key == "run_id")
                    .map(|(_, value)| value.trim().to_string())
            })
            .filter(|run_id| !run_id.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Redis INFO server did not include run_id"))
    }

    pub async fn account_coordinator_guard_state_for_epoch(
        &self,
        expected_epoch: &str,
    ) -> anyhow::Result<AccountCoordinatorGuardState> {
        let script = r#"
            local stored = redis.pcall('GET', KEYS[1])
            if type(stored) == 'table' and stored.err then
                return {2, '', 0}
            end
            if not stored or stored ~= ARGV[1] then
                return {2, stored or '', 0}
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 then
                return {3, stored, recovery_ttl}
            end
            if recovery_ttl == -1 then
                return {2, stored, 0}
            end
            return {1, stored, 0}
        "#;
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.account_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let values: Vec<redis::Value> = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(self.key(ACCOUNT_COORDINATOR_EPOCH_KEY))
            .arg(self.key(ACCOUNT_COORDINATOR_RECOVERY_KEY))
            .arg(expected_epoch)
            .query_async(&mut manager)
            .await?;
        decode_account_coordinator_guard_state(&values)
    }

    pub async fn install_account_coordinator_guard(
        &self,
        coordination_epoch: &str,
        recovery_grace: StdDuration,
    ) -> anyhow::Result<AccountCoordinatorGuardState> {
        let recovery_grace_ms = recovery_grace.as_millis().min(i64::MAX as u128) as i64;
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local recovery_grace_ms = tonumber(ARGV[2]) or 0
            redis.call('SET', KEYS[1], ARGV[1])
            if recovery_grace_ms > 0 then
                local recovery_until = now + recovery_grace_ms
                redis.call('SET', KEYS[2], recovery_until)
                redis.call('PEXPIREAT', KEYS[2], recovery_until)
                return {3, ARGV[1], recovery_grace_ms}
            end
            redis.call('DEL', KEYS[2])
            return {1, ARGV[1], 0}
        "#;
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.account_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let values: Vec<redis::Value> = redis::cmd("EVAL")
            .arg(script)
            .arg(2)
            .arg(self.key(ACCOUNT_COORDINATOR_EPOCH_KEY))
            .arg(self.key(ACCOUNT_COORDINATOR_RECOVERY_KEY))
            .arg(coordination_epoch)
            .arg(recovery_grace_ms)
            .query_async(&mut manager)
            .await?;
        decode_account_coordinator_guard_state(&values)
    }

    pub async fn acquire_account_lease(
        &self,
        pool_id: u64,
        lease_id: &str,
        coordination_epoch: &str,
        max_concurrent_requests: u32,
        global_max_concurrent_requests: u32,
        max_age: Option<StdDuration>,
        cooldown_keys: &[String],
    ) -> anyhow::Result<AccountLeaseAcquireResult> {
        if cooldown_keys.is_empty() {
            anyhow::bail!("account lease acquire requires the pool cooldown key");
        }
        let max_age_ms = max_age.map(|age| age.as_millis() as i64).unwrap_or(0);
        let ttl_secs = max_age
            .map(|age| age.as_secs().saturating_mul(2).max(60) as i64)
            .unwrap_or(0);
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local max_age_ms = tonumber(ARGV[1])
            local max_count = tonumber(ARGV[2])
            local global_max_count = tonumber(ARGV[3])
            local ttl_secs = tonumber(ARGV[4])
            local lease_id = ARGV[5]
            local expected_epoch = ARGV[6]

            local stored_epoch = redis.pcall('GET', KEYS[1])
            if type(stored_epoch) == 'table' and stored_epoch.err then
                return {6, 0, 0, 0, ''}
            end
            if not stored_epoch or stored_epoch ~= expected_epoch then
                return {6, 0, 0, 0, stored_epoch or ''}
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 then
                return {7, recovery_ttl, 0, 0, stored_epoch}
            end
            if recovery_ttl == -1 then
                return {6, 0, 0, 0, stored_epoch}
            end

            if max_age_ms > 0 then
                local expired = redis.call('ZRANGEBYSCORE', KEYS[3], '-inf', now - max_age_ms)
                for _, member in ipairs(expired) do
                    redis.call('ZREM', KEYS[3], member)
                    redis.call('ZREM', KEYS[4], member)
                end
                local global_expired = redis.call('ZRANGEBYSCORE', KEYS[5], '-inf', now - max_age_ms)
                for _, member in ipairs(global_expired) do
                    redis.call('ZREM', KEYS[5], member)
                    redis.call('ZREM', KEYS[6], member)
                end
            end

            local count = redis.call('ZCARD', KEYS[3])
            local global_count = redis.call('ZCARD', KEYS[5])
            redis.call('ZREMRANGEBYSCORE', KEYS[7], '-inf', now)

            if redis.call('ZSCORE', KEYS[7], lease_id) then
                return {5, 0, count, global_count}
            end

            for index = 8, #KEYS do
                if redis.call('EXISTS', KEYS[index]) == 1 then
                    return {2, redis.call('PTTL', KEYS[index]), count, global_count, index - 7}
                end
            end

            if max_count > 0 and count >= max_count then
                return {3, 0, count, global_count}
            end

            if global_max_count > 0 and global_count >= global_max_count then
                return {4, 0, count, global_count}
            end

            redis.call('ZADD', KEYS[3], now, lease_id)
            redis.call('ZADD', KEYS[4], now, lease_id)
            redis.call('ZADD', KEYS[5], now, lease_id)
            redis.call('ZADD', KEYS[6], now, lease_id)
            if ttl_secs > 0 then
                redis.call('EXPIRE', KEYS[3], ttl_secs)
                redis.call('EXPIRE', KEYS[4], ttl_secs)
                redis.call('EXPIRE', KEYS[5], ttl_secs)
                redis.call('EXPIRE', KEYS[6], ttl_secs)
            end
            return {1, 0, count + 1, global_count + 1}
        "#;
        let keys = account_in_flight_keys(pool_id);
        let global_keys = account_global_in_flight_keys();
        let mut manager = self.scheduler_capacity_manager();
        #[cfg(test)]
        self.account_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let mut command = redis::cmd("EVAL");
        command
            .arg(script)
            .arg(7usize.saturating_add(cooldown_keys.len()))
            .arg(self.key(ACCOUNT_COORDINATOR_EPOCH_KEY))
            .arg(self.key(ACCOUNT_COORDINATOR_RECOVERY_KEY))
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(self.key(&keys.released));
        for key in cooldown_keys {
            command.arg(self.key(key));
        }
        let result: Vec<redis::Value> = command
            .arg(max_age_ms)
            .arg(max_concurrent_requests)
            .arg(global_max_concurrent_requests)
            .arg(ttl_secs)
            .arg(lease_id)
            .arg(coordination_epoch)
            .query_async(&mut manager)
            .await?;
        let status = redis_value_i64(&result, 0)?.unwrap_or_default();
        let pool_in_flight_requests = redis_value_i64(&result, 2)?
            .unwrap_or_default()
            .clamp(0, u32::MAX as i64) as u32;
        let global_in_flight_requests = redis_value_i64(&result, 3)?
            .unwrap_or_default()
            .clamp(0, u32::MAX as i64) as u32;
        match status {
            1 => Ok(AccountLeaseAcquireResult::Acquired {
                lease_id: lease_id.to_string(),
                pool_in_flight_requests,
                global_in_flight_requests,
            }),
            2 => {
                let remaining_ms = redis_value_i64(&result, 1)?.unwrap_or(-1);
                let remaining = (remaining_ms >= 0)
                    .then(|| StdDuration::from_millis(remaining_ms.max(1) as u64));
                if redis_value_i64(&result, 4)?.unwrap_or(1) == 1 {
                    Ok(AccountLeaseAcquireResult::PoolCooldown { remaining })
                } else {
                    Ok(AccountLeaseAcquireResult::ModelCooldown { remaining })
                }
            }
            3 => Ok(AccountLeaseAcquireResult::PoolCapacityFull {
                in_flight_requests: pool_in_flight_requests,
            }),
            4 => Ok(AccountLeaseAcquireResult::GlobalCapacityFull {
                in_flight_requests: global_in_flight_requests,
            }),
            5 => Ok(AccountLeaseAcquireResult::Released),
            6 => Ok(AccountLeaseAcquireResult::CoordinatorEpochMismatch {
                coordination_epoch: redis_value_string(&result, 4)?.unwrap_or_default(),
            }),
            7 => Ok(AccountLeaseAcquireResult::CoordinatorRecovering {
                coordination_epoch: redis_value_string(&result, 4)?.unwrap_or_default(),
                remaining: StdDuration::from_millis(
                    redis_value_i64(&result, 1)?.unwrap_or(1).max(1) as u64,
                ),
            }),
            _ => anyhow::bail!("Redis returned an invalid account lease acquire status"),
        }
    }

    pub async fn release_account_leases_batch(
        &self,
        requests: &[AccountLeaseReleaseRequest],
    ) -> anyhow::Result<Vec<AccountLeaseReleaseResult>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let script = r#"
            local request_count = tonumber(ARGV[1])
            local tombstone_ttl_ms = tonumber(ARGV[2])
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local tombstone_expires_at = now + tombstone_ttl_ms
            local result = {}

            local function command_failed(value)
                return type(value) == 'table' and value.err
            end

            for request_index = 1, request_count do
                local key_index = (request_index - 1) * 5
                local arg_index = 3 + (request_index - 1) * 2
                local pending = tonumber(ARGV[arg_index]) == 1
                local lease_id = ARGV[arg_index + 1]
                local completed = 1
                local removed = 0

                if pending then
                    local pruned = redis.pcall('ZREMRANGEBYSCORE', KEYS[key_index + 5], '-inf', now)
                    if command_failed(pruned) then
                        completed = 0
                    end
                    if completed == 1 then
                        local added = redis.pcall('ZADD', KEYS[key_index + 5], tombstone_expires_at, lease_id)
                        if command_failed(added) then
                            completed = 0
                        end
                    end
                    if completed == 1 then
                        local latest = redis.pcall('ZREVRANGE', KEYS[key_index + 5], 0, 0, 'WITHSCORES')
                        if command_failed(latest) then
                            completed = 0
                        elseif latest[2] then
                            local expiry = redis.pcall('PEXPIREAT', KEYS[key_index + 5], math.ceil(tonumber(latest[2])))
                            if command_failed(expiry) then
                                completed = 0
                            end
                        end
                    end
                end

                if completed == 1 then
                    for offset = 1, 4 do
                        local command_result = redis.pcall('ZREM', KEYS[key_index + offset], lease_id)
                        if command_failed(command_result) then
                            completed = 0
                        else
                            removed = removed + tonumber(command_result)
                        end
                    end
                end

                table.insert(result, completed)
                table.insert(result, removed)
            end

            return result
        "#;
        let global_keys = account_global_in_flight_keys();
        let mut command = redis::cmd("EVAL");
        command.arg(script).arg(requests.len().saturating_mul(5));
        for request in requests {
            let keys = account_in_flight_keys(request.pool_id);
            command
                .arg(self.key(&keys.last_seen))
                .arg(self.key(&keys.acquired))
                .arg(self.key(&global_keys.last_seen))
                .arg(self.key(&global_keys.acquired))
                .arg(self.key(&keys.released));
        }
        command
            .arg(requests.len())
            .arg(ACCOUNT_PENDING_LEASE_TOMBSTONE_TTL_MILLIS);
        for request in requests {
            command
                .arg(if request.pending { 1 } else { 0 })
                .arg(&request.lease_id);
        }
        let mut manager = self.scheduler_capacity_manager();
        let values: Vec<i64> = command.query_async(&mut manager).await?;
        if values.len() != requests.len().saturating_mul(2) {
            anyhow::bail!("Redis returned an incomplete account lease release batch");
        }
        Ok(values
            .chunks_exact(2)
            .map(|values| AccountLeaseReleaseResult {
                completed: values[0] == 1,
                removed: values[1] > 0,
            })
            .collect())
    }

    pub async fn touch_account_lease(
        &self,
        pool_id: u64,
        lease_id: &str,
        ttl_secs: usize,
        coordination_epoch: &str,
    ) -> anyhow::Result<bool> {
        let keys = account_in_flight_keys(pool_id);
        let global_keys = account_global_in_flight_keys();
        let script = r#"
            local lease_id = ARGV[1]
            local expected_epoch = ARGV[3]
            local stored_epoch = redis.pcall('GET', KEYS[1])
            if type(stored_epoch) == 'table' and stored_epoch.err then
                return 0
            end
            if not stored_epoch or stored_epoch ~= expected_epoch then
                return 0
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 or recovery_ttl == -1 then
                return 0
            end
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local ttl_secs = tonumber(ARGV[2])

            if not redis.call('ZSCORE', KEYS[4], lease_id) then
                return 0
            end
            if not redis.call('ZSCORE', KEYS[6], lease_id) then
                return 0
            end

            redis.call('ZADD', KEYS[3], now, lease_id)
            redis.call('ZADD', KEYS[5], now, lease_id)
            if ttl_secs > 0 then
                redis.call('EXPIRE', KEYS[3], ttl_secs)
                redis.call('EXPIRE', KEYS[4], ttl_secs)
                redis.call('EXPIRE', KEYS[5], ttl_secs)
                redis.call('EXPIRE', KEYS[6], ttl_secs)
            end
            return 1
        "#;
        let mut manager = self.scheduler_capacity_manager();
        let touched: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(6)
            .arg(self.key(ACCOUNT_COORDINATOR_EPOCH_KEY))
            .arg(self.key(ACCOUNT_COORDINATOR_RECOVERY_KEY))
            .arg(self.key(&keys.last_seen))
            .arg(self.key(&keys.acquired))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired))
            .arg(lease_id)
            .arg(ttl_secs.max(1))
            .arg(coordination_epoch)
            .query_async(&mut manager)
            .await?;
        Ok(touched == 1)
    }

    pub async fn account_coordinator_snapshots(
        &self,
        requests: &[AccountCoordinatorSnapshotRequest],
        max_age: Option<StdDuration>,
        coordination_epoch: &str,
    ) -> anyhow::Result<Vec<AccountCoordinatorSnapshot>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let max_age_ms = max_age.map(|age| age.as_millis() as i64).unwrap_or(0);
        let script = r#"
            local redis_time = redis.call('TIME')
            local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
            local max_age_ms = tonumber(ARGV[1])
            local pool_count = tonumber(ARGV[2])
            local expected_epoch = ARGV[3 + pool_count]

            local stored_epoch = redis.pcall('GET', KEYS[1])
            if type(stored_epoch) == 'table' and stored_epoch.err then
                return {2, '', 0}
            end
            if not stored_epoch or stored_epoch ~= expected_epoch then
                return {2, stored_epoch or '', 0}
            end
            local recovery_ttl = redis.call('PTTL', KEYS[2])
            if recovery_ttl > 0 then
                return {3, stored_epoch, recovery_ttl}
            end
            if recovery_ttl == -1 then
                return {2, stored_epoch, 0}
            end
            if max_age_ms > 0 then
                local expired = redis.call('ZRANGEBYSCORE', KEYS[3], '-inf', now - max_age_ms)
                for _, member in ipairs(expired) do
                    redis.call('ZREM', KEYS[3], member)
                    redis.call('ZREM', KEYS[4], member)
                end
            end

            local global_count = redis.call('ZCARD', KEYS[3])
            local result = {1, stored_epoch, 0}
            local key_index = 5
            for pool_index = 1, pool_count do
                local cooldown_count = tonumber(ARGV[2 + pool_index])
                if max_age_ms > 0 then
                    local expired = redis.call('ZRANGEBYSCORE', KEYS[key_index], '-inf', now - max_age_ms)
                    for _, member in ipairs(expired) do
                        redis.call('ZREM', KEYS[key_index], member)
                        redis.call('ZREM', KEYS[key_index + 1], member)
                    end
                end
                table.insert(result, redis.call('ZCARD', KEYS[key_index]))
                table.insert(result, global_count)
                key_index = key_index + 2
                for _ = 1, cooldown_count do
                    local cooldown_value = redis.pcall('GET', KEYS[key_index])
                    if type(cooldown_value) == 'table' and cooldown_value.err then
                        table.insert(result, '__claude_pool_invalid_redis_type__')
                    else
                        table.insert(result, cooldown_value or '')
                    end
                    table.insert(result, redis.call('PTTL', KEYS[key_index]))
                    key_index = key_index + 1
                end
                local transient_value = redis.pcall('GET', KEYS[key_index])
                if type(transient_value) == 'table' and transient_value.err then
                    table.insert(result, '__claude_pool_invalid_redis_type__')
                else
                    table.insert(result, transient_value or '')
                end
                table.insert(result, redis.call('PTTL', KEYS[key_index]))
                key_index = key_index + 1
                -- 质量状态与并发/冷却在同一次往返中读取。
                -- 账号选择运行态快照 TTL 只有 100ms，是真正的热路径，
                -- 不允许为质量数据新增第二次 Redis 往返。
                local quality_requested = tonumber(ARGV[3 + pool_count + pool_index])
                if quality_requested == 1 then
                    local quality_value = redis.pcall('GET', KEYS[key_index])
                    if type(quality_value) == 'table' and quality_value.err then
                        table.insert(result, '__claude_pool_invalid_redis_type__')
                    else
                        table.insert(result, quality_value or '')
                    end
                    key_index = key_index + 1
                else
                    table.insert(result, '')
                end
            end
            return result
        "#;
        let global_keys = account_global_in_flight_keys();
        let mut manager = self.scheduler_capacity_manager();
        let redis_key_count = requests.iter().fold(4usize, |count, request| {
            count.saturating_add(
                3usize
                    .saturating_add(request.cooldown_keys.len())
                    .saturating_add(usize::from(request.quality_key.is_some())),
            )
        });
        let mut command = redis::cmd("EVAL");
        command
            .arg(script)
            .arg(redis_key_count)
            .arg(self.key(ACCOUNT_COORDINATOR_EPOCH_KEY))
            .arg(self.key(ACCOUNT_COORDINATOR_RECOVERY_KEY))
            .arg(self.key(&global_keys.last_seen))
            .arg(self.key(&global_keys.acquired));
        for request in requests {
            let keys = account_in_flight_keys(request.pool_id);
            command
                .arg(self.key(&keys.last_seen))
                .arg(self.key(&keys.acquired));
            for key in &request.cooldown_keys {
                command.arg(self.key(key));
            }
            command.arg(self.key(&request.transient_failure_key));
            if let Some(quality_key) = &request.quality_key {
                command.arg(self.key(quality_key));
            }
        }
        command.arg(max_age_ms).arg(requests.len());
        for request in requests {
            command.arg(request.cooldown_keys.len());
        }
        command.arg(coordination_epoch);
        for request in requests {
            command.arg(i64::from(request.quality_key.is_some()));
        }
        #[cfg(test)]
        self.account_hot_path_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let result: Vec<redis::Value> = command.query_async(&mut manager).await?;
        let guard_state = decode_account_coordinator_guard_state(&result)?;
        match guard_state {
            AccountCoordinatorGuardState::Ready { .. } => {}
            state => {
                return Err(anyhow::Error::new(AccountCoordinatorGuardError { state }));
            }
        }
        // 每个池固定返回：pool_in_flight、global_in_flight、每个 cooldown 的
        // (value, ttl)、transient (value, ttl)，再加一个质量槽位。质量槽位
        // 无论是否请求都会占位（未请求时为空串），保证游标算术恒定。
        let expected_values = requests.iter().fold(3usize, |count, request| {
            count.saturating_add(
                5usize.saturating_add(request.cooldown_keys.len().saturating_mul(2)),
            )
        });
        if result.len() != expected_values {
            anyhow::bail!("Redis returned an incomplete account coordinator snapshot batch");
        }

        let mut cursor = 3usize;
        let mut snapshots = Vec::with_capacity(requests.len());
        for request in requests {
            let pool_in_flight_requests =
                redis::from_redis_value::<i64>(&result[cursor])?.max(0) as u32;
            cursor += 1;
            let global_in_flight_requests =
                redis::from_redis_value::<i64>(&result[cursor])?.max(0) as u32;
            cursor += 1;
            let mut cooldown_values = Vec::with_capacity(request.cooldown_keys.len());
            let mut cooldown_ttls = Vec::with_capacity(request.cooldown_keys.len());
            for _ in &request.cooldown_keys {
                let value = redis::from_redis_value::<String>(&result[cursor])?;
                cursor += 1;
                let ttl_ms = redis::from_redis_value::<i64>(&result[cursor])?;
                cursor += 1;
                cooldown_values.push((!value.is_empty()).then_some(value));
                cooldown_ttls
                    .push((ttl_ms >= 0).then(|| StdDuration::from_millis(ttl_ms.max(1) as u64)));
            }
            let transient_value = redis::from_redis_value::<String>(&result[cursor])?;
            cursor += 1;
            let transient_ttl_ms = redis::from_redis_value::<i64>(&result[cursor])?;
            cursor += 1;
            let transient_failure_streak = transient_value
                .parse::<u64>()
                .ok()
                .filter(|_| transient_ttl_ms >= 0)
                .unwrap_or_default()
                .min(u64::from(u32::MAX)) as u32;
            let transient_failure_ttl = (transient_ttl_ms >= 0)
                .then(|| StdDuration::from_millis(transient_ttl_ms.max(1) as u64));
            let quality_value = redis::from_redis_value::<String>(&result[cursor])?;
            cursor += 1;
            // 质量数据损坏或缺失时静默退化为 None（中性值），
            // 绝不能因为质量数据解析失败而让整个调度快照报错。
            let quality = (!quality_value.is_empty()
                && quality_value != INVALID_REDIS_TYPE_SENTINEL)
                .then(|| decode_account_quality_state(&quality_value))
                .flatten();
            snapshots.push(AccountCoordinatorSnapshot {
                capacity: AccountCapacityState {
                    pool_in_flight_requests,
                    global_in_flight_requests,
                },
                cooldown_values,
                cooldown_ttls,
                transient_failure_streak,
                transient_failure_ttl,
                quality,
            });
        }
        Ok(snapshots)
    }

    /// 记录质量样本，并维护独立的劣化判定窗口。
    ///
    /// 保留不带窗口参数的 `record_account_quality_sample` 作为兼容入口，
    /// 让现有诊断/测试调用仍保持原有语义；调度主路径传入配置的窗口时长。
    pub async fn record_account_quality_sample_with_window(
        &self,
        pool_id: u64,
        success: bool,
        ttft_ms: Option<u64>,
        latency_ms: Option<u64>,
        tuning: AccountQualitySampleTuning,
    ) -> anyhow::Result<AccountQualityState> {
        let AccountQualitySampleTuning {
            alpha,
            ttl,
            degrade_window,
        } = tuning;
        let script = r#"
            local raw = redis.pcall('GET', KEYS[1])
            if type(raw) == 'table' and raw.err then
                raw = nil
            end
            local state = {}
            if raw then
                local ok, decoded = pcall(cjson.decode, raw)
                if ok and type(decoded) == 'table' then
                    state = decoded
                end
            end
            local success = tonumber(ARGV[1])
            local ttft_ms = tonumber(ARGV[2])
            local latency_ms = tonumber(ARGV[3])
            local alpha = tonumber(ARGV[4])
            local ttl_ms = tonumber(ARGV[5])
            local degrade_window_ms = tonumber(ARGV[6]) or 0
            -- 采样发生在避让期内时，不得用较短的样本 TTL 抹掉
            -- `mark_account_probation` 写入的避让/恢复状态。
            local existing_ttl_ms = redis.call('PTTL', KEYS[1])
            local redis_time = redis.call('TIME')
            local now_ms = tonumber(redis_time[1]) * 1000
                + math.floor(tonumber(redis_time[2]) / 1000)

            local error_rate = tonumber(state['recent_error_rate']) or 0.0
            local sample = 0.0
            if success == 0 then
                sample = 1.0
            end
            error_rate = error_rate + alpha * (sample - error_rate)
            if error_rate < 0 then error_rate = 0 end
            if error_rate > 1 then error_rate = 1 end
            state['recent_error_rate'] = error_rate

            -- 延迟只在成功样本上累计。失败请求的耗时通常是超时或立即拒绝，
            -- 把它混进延迟曲线会同时污染"快"和"慢"两个方向的判断。
            if success == 1 then
                if ttft_ms >= 0 then
                    local prev = tonumber(state['ttft_ewma_ms'])
                    if prev then
                        state['ttft_ewma_ms'] = prev + alpha * (ttft_ms - prev)
                    else
                        state['ttft_ewma_ms'] = ttft_ms
                    end
                end
                if latency_ms >= 0 then
                    local prev = tonumber(state['latency_ewma_ms'])
                    if prev then
                        state['latency_ewma_ms'] = prev + alpha * (latency_ms - prev)
                    else
                        state['latency_ewma_ms'] = latency_ms
                    end
                end
            end

            state['sample_count'] = (tonumber(state['sample_count']) or 0) + 1
            local window_sample_count = tonumber(state['degrade_window_sample_count']) or 0
            local window_failure_count = tonumber(state['degrade_window_failure_count']) or 0
            local window_started_at_ms = tonumber(state['degrade_window_started_at_ms'])
            -- 使用固定窗口而不是永久累加：持续有流量时也必须淘汰旧失败
            -- 证据，否则一次早期故障会在数小时后仍触发避让。
            if degrade_window_ms > 0 and window_started_at_ms
                and now_ms >= window_started_at_ms + degrade_window_ms then
                window_sample_count = 0
                window_failure_count = 0
                window_started_at_ms = now_ms
            elseif degrade_window_ms > 0 and not window_started_at_ms then
                window_started_at_ms = now_ms
            end
            window_sample_count = window_sample_count + 1
            if success == 0 then
                window_failure_count = window_failure_count + 1
            end
            state['degrade_window_sample_count'] = window_sample_count
            state['degrade_window_failure_count'] = window_failure_count
            state['degrade_window_started_at_ms'] = window_started_at_ms
            local write_ttl_ms = ttl_ms
            if existing_ttl_ms > write_ttl_ms then
                write_ttl_ms = existing_ttl_ms
            end
            redis.call('SET', KEYS[1], cjson.encode(state), 'PX', write_ttl_ms)
            return cjson.encode(state)
        "#;
        // Quality sampling is deliberately isolated from the scheduler capacity
        // connection. A burst of detached EWMA writes must not queue behind
        // lease/snapshot commands on the dispatch hot path.
        let mut manager = self.quality_sample_manager();
        let encoded: String = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(account_quality_key(pool_id)))
            .arg(i64::from(success))
            .arg(ttft_ms.map(|value| value as i64).unwrap_or(-1))
            .arg(latency_ms.map(|value| value as i64).unwrap_or(-1))
            .arg(alpha.clamp(0.01, 1.0))
            .arg(ttl.as_millis().max(1) as i64)
            .arg(degrade_window.as_millis() as i64)
            .query_async(&mut manager)
            .await?;
        Ok(decode_account_quality_state(&encoded).unwrap_or_default())
    }

    /// 写入账号临时避让状态，并在已完成恢复爬坡时显式重置退避层级。
    pub async fn mark_account_probation_with_reset(
        &self,
        pool_id: u64,
        probation_until_ms: i64,
        probation_level: u32,
        ttl: StdDuration,
        reset_level: bool,
    ) -> anyhow::Result<()> {
        let script = r#"
            local raw = redis.pcall('GET', KEYS[1])
            if type(raw) == 'table' and raw.err then
                raw = nil
            end
            local state = {}
            if raw then
                local ok, decoded = pcall(cjson.decode, raw)
                if ok and type(decoded) == 'table' then
                    state = decoded
                end
            end
            local until_ms = tonumber(ARGV[1])
            local level = tonumber(ARGV[2])
            local reset_level = tonumber(ARGV[4]) or 0
            local existing = tonumber(state['probation_until_ms']) or 0
            local existing_level = tonumber(state['probation_level']) or 0
            if until_ms > existing then
                state['probation_until_ms'] = until_ms
                state['probation_cleared_at_ms'] = until_ms
                if reset_level == 1 then
                    state['probation_level'] = level
                    existing_level = level
                end
            end
            if level > existing_level then
                state['probation_level'] = level
            end
            redis.call('SET', KEYS[1], cjson.encode(state), 'PX', tonumber(ARGV[3]))
            return 1
        "#;
        let mut manager = self.quality_sample_manager();
        let _: i64 = redis::cmd("EVAL")
            .arg(script)
            .arg(1)
            .arg(self.key(account_quality_key(pool_id)))
            .arg(probation_until_ms)
            .arg(i64::from(probation_level))
            .arg(ttl.as_millis().max(1) as i64)
            .arg(i64::from(reset_level))
            .query_async(&mut manager)
            .await?;
        Ok(())
    }

    pub async fn try_enter_account_dispatch_queue(
        &self,
        lease_id: &str,
        max_queued: u32,
        ttl_secs: u64,
    ) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let admitted: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_ADMIT_SCRIPT)
            .arg(1)
            .arg(self.key(account_global_queue_key()))
            .arg(max_queued)
            .arg(ttl_secs.max(60))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(admitted == 1)
    }

    pub async fn renew_account_dispatch_queue(
        &self,
        lease_id: &str,
        ttl_secs: u64,
    ) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let renewed: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_RENEW_SCRIPT)
            .arg(1)
            .arg(self.key(account_global_queue_key()))
            .arg(ttl_secs.max(60))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(renewed == 1)
    }

    pub async fn leave_account_dispatch_queue(&self, lease_id: &str) -> anyhow::Result<bool> {
        let mut manager = self.scheduler_capacity_manager();
        let removed: i64 = redis::cmd("EVAL")
            .arg(DISPATCH_QUEUE_RELEASE_SCRIPT)
            .arg(1)
            .arg(self.key(account_global_queue_key()))
            .arg(lease_id)
            .query_async(&mut manager)
            .await?;
        Ok(removed > 0)
    }
}

pub(super) fn account_global_queue_key() -> &'static str {
    "account:global:queue_leases:v1"
}

pub(super) fn decode_account_coordinator_guard_state(
    values: &[redis::Value],
) -> anyhow::Result<AccountCoordinatorGuardState> {
    let status = redis_value_i64(values, 0)?
        .ok_or_else(|| anyhow::anyhow!("Redis returned no account coordinator guard status"))?;
    let coordination_epoch = redis_value_string(values, 1)?.unwrap_or_default();
    if coordination_epoch.is_empty() && status != 2 {
        anyhow::bail!("Redis returned no account coordinator epoch");
    }
    match status {
        1 => Ok(AccountCoordinatorGuardState::Ready { coordination_epoch }),
        2 => Ok(AccountCoordinatorGuardState::EpochMismatch { coordination_epoch }),
        3 => Ok(AccountCoordinatorGuardState::Recovering {
            coordination_epoch,
            remaining: StdDuration::from_millis(
                redis_value_i64(values, 2)?.unwrap_or(1).max(1) as u64
            ),
        }),
        _ => anyhow::bail!("Redis returned an invalid account coordinator guard status"),
    }
}

pub(super) struct InFlightKeys {
    pub(super) last_seen: String,
    pub(super) acquired: String,
    pub(super) released: String,
}

pub(super) fn account_in_flight_keys(pool_id: u64) -> InFlightKeys {
    InFlightKeys {
        last_seen: format!("account:inflight:{}:last_seen", pool_id),
        acquired: format!("account:inflight:{}:acquired", pool_id),
        released: format!("account:inflight:{}:released", pool_id),
    }
}

pub(super) fn account_global_in_flight_keys() -> InFlightKeys {
    InFlightKeys {
        last_seen: "account:global:inflight:last_seen".to_string(),
        acquired: "account:global:inflight:acquired".to_string(),
        released: "account:global:inflight:released".to_string(),
    }
}

/// 账号被动质量采样状态的 Redis 键。
pub fn account_quality_key(pool_id: u64) -> String {
    format!("account:{pool_id}:quality")
}

/// 解析 Redis 中的质量状态 JSON。
///
/// 任何解析失败都返回 `None`，由调用方退化为中性值——质量数据是调度优化项，
/// 不是可用性依赖项，绝不能因为它的损坏而影响主请求。
pub(super) fn decode_account_quality_state(raw: &str) -> Option<AccountQualityState> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    let read_f64 = |key: &str| object.get(key).and_then(serde_json::Value::as_f64);
    let positive_f64 = |key: &str| read_f64(key).filter(|value| value.is_finite() && *value >= 0.0);
    Some(AccountQualityState {
        recent_error_rate: read_f64("recent_error_rate")
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0),
        ttft_ewma_ms: positive_f64("ttft_ewma_ms"),
        latency_ewma_ms: positive_f64("latency_ewma_ms"),
        sample_count: read_f64("sample_count")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        probation_until_ms: read_f64("probation_until_ms")
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
        probation_level: read_f64("probation_level")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u32,
        probation_cleared_at_ms: read_f64("probation_cleared_at_ms")
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
        degrade_window_sample_count: read_f64("degrade_window_sample_count")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        degrade_window_failure_count: read_f64("degrade_window_failure_count")
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0) as u64,
        degrade_window_started_at_ms: read_f64("degrade_window_started_at_ms")
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value as i64),
    })
}
