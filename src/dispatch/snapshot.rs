//! 调度职责：snapshot。

use super::*;
use crate::common::contracts::platform::Platform;

#[cfg(test)]
pub(super) const ACCOUNT_AVAILABILITY_CACHE_TTL: Duration = Duration::from_millis(250);

pub(super) const ACCOUNT_STATIC_SNAPSHOT_FRESH_TTL: Duration = Duration::from_secs(5);

pub(super) const ACCOUNT_STATIC_SNAPSHOT_STALE_TTL: Duration = Duration::from_secs(30);

pub(super) const ACCOUNT_STATIC_SNAPSHOT_FAILURE_RETRY: Duration = Duration::from_secs(1);

pub(super) const ACCOUNT_STATIC_SNAPSHOT_REFRESH_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) const ACCOUNT_SELECTION_RUNTIME_SNAPSHOT_TTL: Duration = Duration::from_millis(100);

const ACCOUNT_AUTHORITATIVE_SNAPSHOT_TTL: Duration = Duration::from_millis(250);

const ACCOUNT_AUTHORITATIVE_SNAPSHOT_STALE_TTL: Duration = Duration::from_secs(30);

const ACCOUNT_AUTHORITATIVE_SNAPSHOT_FAILURE_RETRY: Duration = Duration::from_millis(100);

pub(super) const ACCOUNT_AUTHORITATIVE_SNAPSHOT_WAIT_TIMEOUT: Duration =
    Duration::from_millis(2_250);

const ACCOUNT_LOCAL_MUTATION_AUTHORITATIVE_FRESH_TTL: Duration = Duration::from_secs(5);

const ACCOUNT_STATIC_SNAPSHOT_JITTER_PERCENT: u8 = 10;

fn decode_account_cooldown_reason(raw: &str) -> Option<String> {
    if let Some(reason) = raw.strip_prefix("cooldown:") {
        return (!reason.trim().is_empty()).then(|| reason.to_string());
    }
    #[derive(serde::Deserialize)]
    struct LegacyCooldown {
        reason: String,
    }
    let old = serde_json::from_str::<LegacyCooldown>(raw).ok()?;
    (!old.reason.trim().is_empty()).then_some(old.reason)
}

#[cfg(test)]
#[test]
fn cooldown_reason_accepts_legacy_objects_and_tagged_scalars_only() {
    assert_eq!(
        decode_account_cooldown_reason("cooldown:busy").as_deref(),
        Some("busy")
    );
    assert_eq!(
        decode_account_cooldown_reason(r#"{"reason":"busy","model":"test"}"#).as_deref(),
        Some("busy")
    );
    for malformed in ["", "cooldown:  ", "busy", "{}", "{invalid", r#""broken""#] {
        assert_eq!(decode_account_cooldown_reason(malformed), None);
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct PoolAvailabilitySnapshot {
    pub(super) eligible_pools: usize,
    pub(super) available_pools: usize,
    pub(super) temporary_unavailable_pools: usize,
    pub(super) coordinator_unavailable: bool,
    pub(super) coordinator_unavailable_kind: Option<PoolCoordinatorUnavailableKind>,
    pub(super) invalid_runtime_pools: usize,
    pub(super) wait_reason: Option<PoolCapacityWaitReason>,
    pub(super) wait_for: Option<Duration>,
    pub(super) cooldown_reason: Option<String>,
    pub(super) cooldown_scope: Option<PoolCooldownScope>,
    pub(super) cooldown_remaining_secs: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct PoolSelectionSnapshot {
    pub(super) selected_pool: Option<Account>,
    pub(super) availability: PoolAvailabilitySnapshot,
    pub(super) degraded_fallback_local_lease: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct PoolRuntimeSnapshot {
    pub(super) in_flight: u32,
    pub(super) global_in_flight: u32,
    pub(super) pool_cooldown_remaining_secs: u64,
    pub(super) pool_cooldown_reason: Option<String>,
    pub(super) model_cooldown: Option<(u64, Option<String>)>,
    pub(super) transient_failure_streak: u32,
    pub(super) transient_failure_ttl: Option<Duration>,
    /// 被动质量采样状态；`None` 表示无数据，评分时按中性值处理。
    pub(super) quality: Option<AccountQualityState>,
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(super) struct CachedPoolAvailabilitySnapshot {
    pub(super) cache_key: String,
    pub(super) snapshot: PoolAvailabilitySnapshot,
    pub(super) expires_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SelectionRuntimeSnapshotKey {
    pub(super) platform: Platform,
    pub(super) pool_ids: Vec<u64>,
    pub(super) models: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedSelectionRuntimeSnapshot {
    pub(super) key: SelectionRuntimeSnapshotKey,
    pub(super) snapshots: Vec<Result<PoolRuntimeSnapshot, String>>,
    pub(super) expires_at: Instant,
}

pub(super) fn materialize_selection_runtime_snapshots(
    snapshots: Vec<Result<PoolRuntimeSnapshot, String>>,
) -> Vec<anyhow::Result<PoolRuntimeSnapshot>> {
    snapshots
        .into_iter()
        .map(|snapshot| snapshot.map_err(anyhow::Error::msg))
        .collect()
}

#[derive(Debug, Clone)]
pub(super) struct CachedStaticPoolSnapshot {
    pub(super) generation: u64,
    pub(super) pools: Arc<Vec<AccountEligibility>>,
    pools_by_platform: HashMap<Platform, Arc<Vec<AccountEligibility>>>,
    pub(super) fresh_until: Instant,
    pub(super) stale_until: Instant,
    load_succeeded: bool,
}

#[derive(Debug, Clone)]
pub(super) struct CachedAuthoritativePoolSnapshot {
    pub(super) generation: u64,
    pub(super) result: Result<Arc<Vec<Account>>, AccountSelectionUnavailable>,
    pools_by_platform: HashMap<Platform, Arc<Vec<Account>>>,
    pub(super) fresh_until: Instant,
    pub(super) stale_until: Instant,
}

#[derive(Debug, Clone)]
pub(super) enum CachedStaticPoolSnapshotState {
    Fresh(Arc<Vec<AccountEligibility>>),
    Stale(Arc<Vec<AccountEligibility>>),
}

#[derive(Debug, Clone)]
pub(super) enum CachedAuthoritativePoolSnapshotState {
    Fresh(Result<Arc<Vec<Account>>, AccountSelectionUnavailable>),
    Stale(Arc<Vec<Account>>),
}

fn empty_static_pool_snapshot() -> Arc<Vec<AccountEligibility>> {
    static EMPTY: OnceLock<Arc<Vec<AccountEligibility>>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Vec::new())).clone()
}

fn empty_authoritative_pool_snapshot() -> Arc<Vec<Account>> {
    static EMPTY: OnceLock<Arc<Vec<Account>>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Vec::new())).clone()
}

fn platform_pool_buckets<T: Clone>(
    pools: &Arc<Vec<T>>,
    platform_of: impl Fn(&T) -> Platform,
) -> HashMap<Platform, Arc<Vec<T>>> {
    let Some(first) = pools.first().map(&platform_of) else {
        return HashMap::new();
    };
    if pools.iter().all(|pool| platform_of(pool) == first) {
        return HashMap::from([(first, pools.clone())]);
    }
    let mut buckets: HashMap<Platform, Vec<T>> = HashMap::new();
    for pool in pools.iter() {
        buckets
            .entry(platform_of(pool))
            .or_default()
            .push(pool.clone());
    }
    buckets
        .into_iter()
        .map(|(platform, pools)| (platform, Arc::new(pools)))
        .collect()
}

#[cfg(test)]
struct StaticPoolBackgroundRefreshActivity {
    pub(super) in_flight: Arc<AtomicU64>,
}

#[cfg(test)]
impl Drop for StaticPoolBackgroundRefreshActivity {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

impl PoolAvailabilitySnapshot {
    pub(super) fn has_temporary_unavailable_pool(&self) -> bool {
        self.temporary_unavailable_pools > 0
    }

    pub(super) fn default_retry_attempts(&self, payload_guard_retry_enabled: bool) -> usize {
        self.eligible_pools
            .max(1)
            .saturating_add(usize::from(payload_guard_retry_enabled))
    }

    pub(super) fn mark_cooldown(
        &mut self,
        remaining_secs: u64,
        reason: Option<String>,
        scope: PoolCooldownScope,
    ) {
        let remaining_secs = remaining_secs.max(1);
        let wait_for = Duration::from_secs(remaining_secs);
        let should_replace = self
            .wait_for
            .map(|existing| wait_for < existing)
            .unwrap_or(true);
        if should_replace {
            self.wait_for = Some(wait_for);
            self.cooldown_remaining_secs = Some(remaining_secs);
            self.cooldown_reason = reason;
            self.cooldown_scope = Some(scope);
        }
        let wait_reason = if self.cooldown_reason.as_deref() == Some("model_unavailable") {
            PoolCapacityWaitReason::ModelUnavailable
        } else {
            PoolCapacityWaitReason::Cooldown
        };
        self.wait_reason.get_or_insert(wait_reason);
        if self.wait_reason == Some(PoolCapacityWaitReason::Cooldown)
            && wait_reason == PoolCapacityWaitReason::ModelUnavailable
        {
            self.wait_reason = Some(wait_reason);
        }
    }

    pub(super) fn capacity_context(&self) -> PoolCapacityWaitContext {
        PoolCapacityWaitContext {
            reason: self.wait_reason.unwrap_or(PoolCapacityWaitReason::Full),
            wait_for: self.wait_for,
            cooldown_reason: self.cooldown_reason.clone(),
            cooldown_scope: self.cooldown_scope,
            cooldown_remaining_secs: self.cooldown_remaining_secs,
            eligible_pools: self.eligible_pools,
            available_pools: self.available_pools,
            temporary_unavailable_pools: self.temporary_unavailable_pools,
            coordinator_unavailable_kind: self.coordinator_unavailable_kind,
        }
    }
}

pub(super) fn selection_unavailable_snapshot(
    unavailable: AccountSelectionUnavailable,
) -> PoolSelectionSnapshot {
    PoolSelectionSnapshot {
        selected_pool: None,
        availability: PoolAvailabilitySnapshot {
            temporary_unavailable_pools: 1,
            coordinator_unavailable: true,
            coordinator_unavailable_kind: Some(unavailable.kind.coordinator_kind()),
            wait_reason: Some(PoolCapacityWaitReason::CoordinatorUnavailable),
            wait_for: Some(unavailable.retry_after),
            ..PoolAvailabilitySnapshot::default()
        },
        degraded_fallback_local_lease: false,
    }
}

fn decode_pool_runtime_snapshot(
    pool_id: u64,
    models: &[String],
    cooldown_keys: &[String],
    coordinator: AccountCoordinatorSnapshot,
) -> anyhow::Result<PoolRuntimeSnapshot> {
    if coordinator.cooldown_values.len() != cooldown_keys.len()
        || coordinator.cooldown_ttls.len() != cooldown_keys.len()
    {
        anyhow::bail!("Redis returned an incomplete account coordinator snapshot");
    }

    let mut snapshot = PoolRuntimeSnapshot {
        in_flight: coordinator.capacity.pool_in_flight_requests,
        global_in_flight: coordinator.capacity.global_in_flight_requests,
        transient_failure_streak: coordinator.transient_failure_streak,
        transient_failure_ttl: coordinator.transient_failure_ttl,
        quality: coordinator.quality,
        ..PoolRuntimeSnapshot::default()
    };
    if let Some(raw) = coordinator
        .cooldown_values
        .first()
        .and_then(Option::as_deref)
    {
        let reason = decode_account_cooldown_reason(raw)
            .ok_or_else(|| anyhow::anyhow!("invalid account cooldown for pool {pool_id}"))?;
        let remaining = coordinator
            .cooldown_ttls
            .first()
            .and_then(|remaining| *remaining)
            .ok_or_else(|| {
                anyhow::anyhow!("account cooldown for pool {pool_id} is missing a Redis TTL")
            })?;
        snapshot.pool_cooldown_remaining_secs =
            remaining.as_millis().saturating_add(999) as u64 / 1_000;
        snapshot.pool_cooldown_remaining_secs = snapshot.pool_cooldown_remaining_secs.max(1);
        snapshot.pool_cooldown_reason = Some(reason);
    }

    if snapshot.pool_cooldown_remaining_secs == 0 {
        for (((model, _key), raw), remaining) in models
            .iter()
            .zip(cooldown_keys.iter().skip(1))
            .zip(coordinator.cooldown_values.iter().skip(1))
            .zip(coordinator.cooldown_ttls.iter().skip(1))
        {
            let Some(raw) = raw.as_deref() else {
                continue;
            };
            let reason = decode_account_cooldown_reason(raw).ok_or_else(|| {
                anyhow::anyhow!("invalid account model cooldown for pool {pool_id}, model {model}")
            })?;
            let remaining = remaining.ok_or_else(|| {
                anyhow::anyhow!(
                    "account model cooldown for pool {pool_id}, model {model} is missing a Redis TTL"
                )
            })?;
            let remaining_secs = (remaining.as_millis().saturating_add(999) / 1_000).max(1) as u64;
            if snapshot
                .model_cooldown
                .as_ref()
                .map(|(selected_secs, _)| remaining_secs < *selected_secs)
                .unwrap_or(true)
            {
                snapshot.model_cooldown = Some((remaining_secs, Some(reason)));
            }
        }
    }
    Ok(snapshot)
}

impl DispatchManager {
    #[cfg(test)]
    pub(super) fn with_static_pool_snapshot_ttl(mut self, ttl: Duration) -> Self {
        self.static_pool_snapshot_fresh_ttl = ttl.max(Duration::from_millis(1));
        self.static_pool_snapshot_stale_ttl = self
            .static_pool_snapshot_stale_ttl
            .max(self.static_pool_snapshot_fresh_ttl);
        self
    }

    #[cfg(test)]
    pub(super) fn with_static_pool_snapshot_timing(
        mut self,
        fresh_ttl: Duration,
        stale_ttl: Duration,
        failure_retry: Duration,
        refresh_timeout: Duration,
    ) -> Self {
        self.static_pool_snapshot_fresh_ttl = fresh_ttl.max(Duration::from_millis(1));
        self.static_pool_snapshot_stale_ttl = stale_ttl
            .max(self.static_pool_snapshot_fresh_ttl)
            .max(Duration::from_millis(1));
        self.static_pool_snapshot_failure_retry = failure_retry.max(Duration::from_millis(1));
        self.static_pool_snapshot_refresh_timeout = refresh_timeout.max(Duration::from_millis(1));
        self
    }

    #[cfg(test)]
    pub(super) fn with_authoritative_pool_snapshot_timeouts(
        mut self,
        query_timeout: Duration,
        wait_timeout: Duration,
    ) -> Self {
        self.authoritative_pool_snapshot_query_timeout =
            query_timeout.max(Duration::from_millis(1));
        self.authoritative_pool_snapshot_wait_timeout = wait_timeout.max(Duration::from_millis(1));
        self
    }

    pub fn invalidate_static_pool_snapshot(&self) {
        self.static_pool_snapshot_generation
            .fetch_add(1, Ordering::AcqRel);
        self.static_pool_snapshot.lock().take();
        self.authoritative_pool_snapshot.lock().take();
        self.local_mutation_dispatch_trust.lock().clear();
        self.invalidate_account_policy_state();
    }

    pub(super) fn static_snapshot_ttls(&self, generation: u64) -> (Duration, Duration) {
        let fresh_ttl = deterministic_duration_jitter(
            self.static_pool_snapshot_fresh_ttl,
            ACCOUNT_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x4652_4553_48,
        );
        let stale_ttl = deterministic_duration_jitter(
            self.static_pool_snapshot_stale_ttl,
            ACCOUNT_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x5354_414c_45,
        )
        .max(fresh_ttl);
        (fresh_ttl, stale_ttl)
    }

    pub(super) fn publish_static_pool_snapshot_arc(
        &self,
        generation: u64,
        pools: Arc<Vec<AccountEligibility>>,
        load_succeeded: bool,
        fresh_ttl: Duration,
        stale_ttl: Duration,
    ) -> Option<Arc<Vec<AccountEligibility>>> {
        let now = Instant::now();
        let mut snapshot = self.static_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return None;
        }
        *snapshot = Some(CachedStaticPoolSnapshot {
            generation,
            pools: pools.clone(),
            pools_by_platform: platform_pool_buckets(&pools, |pool| pool.platform),
            fresh_until: now + fresh_ttl,
            stale_until: now + stale_ttl.max(fresh_ttl),
            load_succeeded,
        });
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            snapshot.take();
            return None;
        }
        drop(snapshot);
        self.notify_capacity_state_changed();
        Some(pools)
    }

    pub(super) fn publish_authoritative_pool_snapshot_success_arc(
        &self,
        generation: u64,
        pools: Arc<Vec<Account>>,
        fresh_ttl: Duration,
        stale_ttl: Duration,
    ) -> bool {
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        let now = Instant::now();
        let mut snapshot = self.authoritative_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        *snapshot = Some(CachedAuthoritativePoolSnapshot {
            generation,
            pools_by_platform: platform_pool_buckets(&pools, |pool| pool.platform),
            result: Ok(pools),
            fresh_until: now + fresh_ttl,
            stale_until: now + stale_ttl.max(fresh_ttl),
        });
        drop(snapshot);
        self.notify_capacity_state_changed();
        true
    }

    pub(super) fn sort_authoritative_pools(pools: &mut [Account]) {
        pools.sort_by_key(|pool| (pool.priority, pool.id));
    }

    pub(super) fn sort_static_pool_eligibility(pools: &mut [AccountEligibility]) {
        pools.sort_by_key(|pool| pool.id);
    }

    pub(super) fn apply_local_account_snapshot_mutation(
        &self,
        upsert_pool: Option<&Account>,
        delete_pool_id: Option<u64>,
    ) {
        let generation = self
            .static_pool_snapshot_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let now = Instant::now();
        let delete_pool_id = delete_pool_id.or_else(|| upsert_pool.map(|pool| pool.id));
        let upsert_pool_id = upsert_pool.map(|pool| pool.id);

        let previous_static_pools = self
            .static_pool_snapshot
            .lock()
            .as_ref()
            .filter(|snapshot| snapshot.load_succeeded && snapshot.stale_until > now)
            .map(|snapshot| snapshot.pools.as_ref().clone());
        let had_previous_static_pools = previous_static_pools.is_some();
        let mut static_pools = previous_static_pools.unwrap_or_default();
        static_pools.retain(|pool| Some(pool.id) != delete_pool_id);
        if let Some(pool) = upsert_pool {
            static_pools.push(account_eligibility_from_pool(pool));
        }
        Self::sort_static_pool_eligibility(&mut static_pools);
        // 只有手里有一份完整的旧快照时才能就地合并本次变更；旧快照已过期时直接作废，
        // 让下一次请求从 PgSQL 读全量。否则"只含本次变更账号"的快照会被当成完整列表，
        // 其它账号在新快照过期前全部不可调度（低流量时编辑账号即触发）。
        if had_previous_static_pools {
            let (static_fresh_ttl, static_stale_ttl) = self.static_snapshot_ttls(generation);
            let _ = self.publish_static_pool_snapshot_arc(
                generation,
                Arc::new(static_pools),
                true,
                static_fresh_ttl,
                static_stale_ttl,
            );
        } else {
            self.static_pool_snapshot.lock().take();
        }

        let previous_authoritative_pools = self
            .authoritative_pool_snapshot
            .lock()
            .as_ref()
            .filter(|snapshot| {
                snapshot.stale_until > now
                    && snapshot
                        .result
                        .as_ref()
                        .is_ok_and(|pools| !pools.is_empty())
            })
            .and_then(|snapshot| {
                snapshot
                    .result
                    .as_ref()
                    .ok()
                    .map(|pools| pools.as_ref().clone())
            });
        let had_previous_authoritative_pools = previous_authoritative_pools.is_some();
        let mut authoritative_pools = previous_authoritative_pools.unwrap_or_default();
        authoritative_pools.retain(|pool| Some(pool.id) != delete_pool_id);
        if let Some(pool) = upsert_pool {
            authoritative_pools.push(pool.clone());
        }
        Self::sort_authoritative_pools(&mut authoritative_pools);
        // 同上：没有完整旧快照就不发布局部快照，交给下一次读取走 PgSQL 全量加载。
        if had_previous_authoritative_pools {
            let _ = self.publish_authoritative_pool_snapshot_success_arc(
                generation,
                Arc::new(authoritative_pools),
                ACCOUNT_LOCAL_MUTATION_AUTHORITATIVE_FRESH_TTL,
                ACCOUNT_AUTHORITATIVE_SNAPSHOT_STALE_TTL,
            );
        } else {
            self.authoritative_pool_snapshot.lock().take();
        }

        let mut trust = self.local_mutation_dispatch_trust.lock();
        if let Some(pool_id) = delete_pool_id {
            trust.retain(|(existing_pool_id, _), _| *existing_pool_id != pool_id);
        }
        if let Some(pool) = upsert_pool.filter(|pool| {
            pool.api_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        }) {
            trust.insert(
                (pool.id, pool.revision),
                now + ACCOUNT_LOCAL_MUTATION_DISPATCH_TRUST_TTL,
            );
        }
        match upsert_pool_id {
            Some(pool_id) if upsert_pool_id != delete_pool_id => {
                trust.retain(|(existing_pool_id, revision), _| {
                    *existing_pool_id != pool_id
                        || Some(*revision) == upsert_pool.map(|pool| pool.revision)
                });
            }
            _ => {}
        }
        self.invalidate_account_policy_state();
    }

    pub fn notify_account_data_changed_with_local_pool(
        &self,
        reason: &'static str,
        pool: &Account,
    ) {
        self.apply_local_account_snapshot_mutation(Some(pool), None);
        self.publish_account_data_changed_async(reason, Some(pool.id));
    }

    pub fn notify_account_deleted(&self, reason: &'static str, pool_id: u64) {
        self.apply_local_account_snapshot_mutation(None, Some(pool_id));
        self.forget_account_dispatch_counter(pool_id);
        let shard_index = lease::local_account_gate_shard(pool_id);
        let mut gates = self.local_account_concurrency_gates[shard_index].lock();
        if gates
            .get(&pool_id)
            .is_some_and(|gate| gate.in_flight() == 0)
        {
            gates.remove(&pool_id);
        }
        self.publish_account_data_changed_async(reason, Some(pool_id));
    }

    pub fn invalidate_account_policy_state(&self) {
        self.selection_runtime_snapshot.lock().take();
        #[cfg(test)]
        self.availability_cache.lock().take();
        self.notify_capacity_state_changed();
    }

    pub(super) fn invalidate_account_runtime_capacity_state(&self) {
        self.selection_runtime_snapshot.lock().take();
        #[cfg(test)]
        self.availability_cache.lock().take();
    }

    pub(super) fn observe_pool_data_generation(&self, generation: u64) -> bool {
        let mut observed = self.observed_pool_data_generation.load(Ordering::Acquire);
        loop {
            if generation <= observed {
                return false;
            }
            match self.observed_pool_data_generation.compare_exchange_weak(
                observed,
                generation,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.invalidate_static_pool_snapshot();
                    return true;
                }
                Err(current) => observed = current,
            }
        }
    }

    pub fn observe_account_data_event(&self, payload: &str) -> bool {
        let value = match serde_json::from_str::<serde_json::Value>(payload) {
            Ok(value) => value,
            Err(_) => return false,
        };
        let generation = value.get("generation").and_then(serde_json::Value::as_u64);
        let origin = value.get("origin").and_then(serde_json::Value::as_str);
        if origin.is_some_and(|origin| origin == self.instance_id) {
            if let Some(generation) = generation {
                self.observed_pool_data_generation
                    .fetch_max(generation, Ordering::AcqRel);
            }
            return false;
        }
        generation.is_some_and(|generation| self.observe_pool_data_generation(generation))
    }

    pub async fn publish_account_data_changed(
        &self,
        reason: &str,
        pool_id: Option<u64>,
    ) -> anyhow::Result<u64> {
        self.invalidate_static_pool_snapshot();
        let generation = self
            .redis
            .publish_account_data_changed(reason, pool_id)
            .await?;
        self.observed_pool_data_generation
            .fetch_max(generation, Ordering::AcqRel);
        Ok(generation)
    }

    pub(super) fn publish_account_data_changed_async(
        &self,
        reason: &'static str,
        pool_id: Option<u64>,
    ) {
        let redis = self.redis.clone();
        let observed_generation = self.observed_pool_data_generation.clone();
        let origin = self.instance_id.clone();
        tokio::spawn(async move {
            match redis
                .publish_account_data_changed_with_origin(reason, pool_id, Some(origin.as_str()))
                .await
            {
                Ok(generation) => {
                    observed_generation.fetch_max(generation, Ordering::AcqRel);
                }
                Err(err) => tracing::warn!(
                    reason,
                    pool_id = ?pool_id,
                    error = %err,
                    "发布账号数据跨实例失效通知失败"
                ),
            }
        });
    }

    fn static_pool_snapshot_state_for_platform(
        &self,
        generation: u64,
        platform: Option<Platform>,
    ) -> Option<CachedStaticPoolSnapshotState> {
        let now = Instant::now();
        let snapshot = self.static_pool_snapshot.lock();
        let cached = snapshot
            .as_ref()
            .filter(|cached| cached.generation == generation && cached.stale_until > now)?;
        let pools = match platform {
            Some(platform) => cached
                .pools_by_platform
                .get(&platform)
                .cloned()
                .unwrap_or_else(empty_static_pool_snapshot),
            None => cached.pools.clone(),
        };
        Some(if cached.fresh_until > now {
            CachedStaticPoolSnapshotState::Fresh(pools)
        } else {
            CachedStaticPoolSnapshotState::Stale(pools)
        })
    }

    pub(super) fn spawn_static_pool_snapshot_refresh(
        &self,
        generation: u64,
        refresh_guard: OwnedMutexGuard<()>,
    ) {
        #[cfg(test)]
        let activity = {
            self.static_pool_snapshot_background_refreshes
                .fetch_add(1, Ordering::Relaxed);
            self.static_pool_snapshot_background_in_flight
                .fetch_add(1, Ordering::AcqRel);
            StaticPoolBackgroundRefreshActivity {
                in_flight: self.static_pool_snapshot_background_in_flight.clone(),
            }
        };
        let manager = self.clone();
        tokio::spawn(async move {
            #[cfg(test)]
            let _activity = activity;
            let deadline = Instant::now() + manager.static_pool_snapshot_refresh_timeout;
            let _ = manager
                .refresh_static_pool_snapshot(generation, refresh_guard, deadline)
                .await;
        });
    }

    pub(super) fn maybe_spawn_static_pool_snapshot_refresh(&self, generation: u64) {
        let Ok(refresh_guard) = self
            .static_pool_snapshot_refresh_lock
            .clone()
            .try_lock_owned()
        else {
            return;
        };
        self.spawn_static_pool_snapshot_refresh(generation, refresh_guard);
    }

    pub(super) fn publish_static_pool_snapshot_success(
        &self,
        generation: u64,
        pools: Vec<AccountEligibility>,
    ) -> Option<Arc<Vec<AccountEligibility>>> {
        let pools = Arc::new(pools);
        let (fresh_ttl, stale_ttl) = self.static_snapshot_ttls(generation);
        self.publish_static_pool_snapshot_arc(generation, pools, true, fresh_ttl, stale_ttl)
    }

    pub(super) fn publish_static_pool_snapshot_failure(
        &self,
        generation: u64,
    ) -> Option<Arc<Vec<AccountEligibility>>> {
        let now = Instant::now();
        let failure_retry = deterministic_duration_jitter(
            self.static_pool_snapshot_failure_retry,
            ACCOUNT_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x4641_494c,
        );
        let stale_ttl = deterministic_duration_jitter(
            self.static_pool_snapshot_stale_ttl,
            ACCOUNT_STATIC_SNAPSHOT_JITTER_PERCENT,
            generation ^ 0x5354_414c_45,
        );
        let mut snapshot = self.static_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return None;
        }
        let preserved = snapshot.as_ref().filter(|cached| {
            cached.generation == generation && cached.load_succeeded && cached.stale_until > now
        });
        let (pools, pools_by_platform, fresh_until, stale_until, load_succeeded) = match preserved {
            Some(cached) => (
                cached.pools.clone(),
                cached.pools_by_platform.clone(),
                (now + failure_retry).min(cached.stale_until),
                cached.stale_until,
                true,
            ),
            None => (
                empty_static_pool_snapshot(),
                HashMap::new(),
                now + failure_retry,
                now + stale_ttl,
                false,
            ),
        };
        *snapshot = Some(CachedStaticPoolSnapshot {
            generation,
            pools: pools.clone(),
            pools_by_platform,
            fresh_until,
            stale_until: stale_until.max(fresh_until),
            load_succeeded,
        });
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            snapshot.take();
            return None;
        }
        Some(pools)
    }

    pub(super) async fn refresh_static_pool_snapshot(
        &self,
        generation: u64,
        _refresh_guard: OwnedMutexGuard<()>,
        deadline: Instant,
    ) -> Option<Arc<Vec<AccountEligibility>>> {
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return None;
        }

        #[cfg(test)]
        self.static_pool_snapshot_pg_loads
            .fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let pools =
            match tokio::time::timeout_at(deadline, self.postgres.list_account_eligibility()).await
            {
                Ok(Ok(pools)) => pools,
                Ok(Err(err)) => {
                    tracing::warn!(
                        error = %err,
                        snapshot_generation = generation,
                        refresh_ms = started.elapsed().as_millis(),
                        "加载账号静态资格快照失败，短期负缓存后重试"
                    );
                    return self.publish_static_pool_snapshot_failure(generation);
                }
                Err(_) => {
                    tracing::warn!(
                        snapshot_generation = generation,
                        refresh_timeout_ms = self.static_pool_snapshot_refresh_timeout.as_millis(),
                        "加载账号静态资格快照超时，短期负缓存后重试"
                    );
                    return self.publish_static_pool_snapshot_failure(generation);
                }
            };
        self.publish_static_pool_snapshot_success(generation, pools)
    }

    pub(super) async fn load_static_pool_snapshot_for_platform(
        &self,
        platform: Platform,
    ) -> Arc<Vec<AccountEligibility>> {
        self.load_static_pool_snapshot_inner(Some(platform)).await
    }

    async fn load_static_pool_snapshot_inner(
        &self,
        platform: Option<Platform>,
    ) -> Arc<Vec<AccountEligibility>> {
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.static_pool_snapshot_state_for_platform(generation, platform) {
            Some(CachedStaticPoolSnapshotState::Fresh(pools)) => return pools,
            Some(CachedStaticPoolSnapshotState::Stale(pools)) => {
                self.maybe_spawn_static_pool_snapshot_refresh(generation);
                return pools;
            }
            None => {}
        }

        let deadline = Instant::now() + self.static_pool_snapshot_refresh_timeout;
        let refresh_guard = match tokio::time::timeout_at(
            deadline,
            self.static_pool_snapshot_refresh_lock.clone().lock_owned(),
        )
        .await
        {
            Ok(refresh_guard) => refresh_guard,
            Err(_) => return empty_static_pool_snapshot(),
        };
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.static_pool_snapshot_state_for_platform(generation, platform) {
            Some(CachedStaticPoolSnapshotState::Fresh(pools)) => pools,
            Some(CachedStaticPoolSnapshotState::Stale(pools)) => {
                self.spawn_static_pool_snapshot_refresh(generation, refresh_guard);
                pools
            }
            None => {
                let pools = self
                    .refresh_static_pool_snapshot(generation, refresh_guard, deadline)
                    .await;
                match platform {
                    None => pools.unwrap_or_else(empty_static_pool_snapshot),
                    Some(_) => {
                        match self.static_pool_snapshot_state_for_platform(generation, platform) {
                            Some(
                                CachedStaticPoolSnapshotState::Fresh(pools)
                                | CachedStaticPoolSnapshotState::Stale(pools),
                            ) => pools,
                            None => empty_static_pool_snapshot(),
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn static_pool_snapshot_pg_loads_for_test(&self) -> u64 {
        self.static_pool_snapshot_pg_loads.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn static_pool_snapshot_generation_for_test(&self) -> u64 {
        self.static_pool_snapshot_generation.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn static_pool_snapshot_cached_generation_for_test(&self) -> Option<u64> {
        self.static_pool_snapshot
            .lock()
            .as_ref()
            .map(|snapshot| snapshot.generation)
    }

    #[cfg(test)]
    pub(super) fn static_pool_snapshot_background_refreshes_for_test(&self) -> u64 {
        self.static_pool_snapshot_background_refreshes
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn static_pool_snapshot_background_in_flight_for_test(&self) -> u64 {
        self.static_pool_snapshot_background_in_flight
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn static_pool_snapshot_pool_count_for_test(&self) -> Option<usize> {
        self.static_pool_snapshot
            .lock()
            .as_ref()
            .map(|snapshot| snapshot.pools.len())
    }

    fn cached_authoritative_pool_snapshot_state(
        &self,
        generation: u64,
        platform: Option<Platform>,
    ) -> Option<CachedAuthoritativePoolSnapshotState> {
        let now = Instant::now();
        self.authoritative_pool_snapshot
            .lock()
            .as_ref()
            .filter(|snapshot| snapshot.generation == generation && snapshot.stale_until > now)
            .map(|snapshot| {
                let result = snapshot
                    .result
                    .as_ref()
                    .map(|pools| match platform {
                        Some(platform) => snapshot
                            .pools_by_platform
                            .get(&platform)
                            .cloned()
                            .unwrap_or_else(empty_authoritative_pool_snapshot),
                        None => pools.clone(),
                    })
                    .map_err(Clone::clone);
                if snapshot.fresh_until > now {
                    CachedAuthoritativePoolSnapshotState::Fresh(result)
                } else {
                    match result {
                        Ok(pools) => CachedAuthoritativePoolSnapshotState::Stale(pools),
                        Err(err) => CachedAuthoritativePoolSnapshotState::Fresh(Err(err)),
                    }
                }
            })
    }

    pub(super) fn publish_authoritative_pool_snapshot(
        &self,
        generation: u64,
        result: Result<Arc<Vec<Account>>, AccountSelectionUnavailable>,
    ) -> bool {
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        let now = Instant::now();
        let mut snapshot = self.authoritative_pool_snapshot.lock();
        if self.static_pool_snapshot_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        let result = match result {
            Ok(pools) => Ok(pools),
            Err(err) => {
                let existing_pools = snapshot
                    .as_ref()
                    .filter(|existing| {
                        existing.generation == generation
                            && existing.stale_until > now
                            && existing.result.is_ok()
                    })
                    .and_then(|existing| match &existing.result {
                        Ok(pools) => Some((
                            existing.stale_until,
                            pools.clone(),
                            existing.pools_by_platform.clone(),
                        )),
                        Err(_) => None,
                    });
                if let Some((stale_until, pools, pools_by_platform)) = existing_pools {
                    *snapshot = Some(CachedAuthoritativePoolSnapshot {
                        generation,
                        pools_by_platform,
                        result: Ok(pools),
                        fresh_until: now + ACCOUNT_AUTHORITATIVE_SNAPSHOT_FAILURE_RETRY,
                        stale_until,
                    });
                    drop(snapshot);
                    self.notify_capacity_state_changed();
                    return true;
                }
                Err(err)
            }
        };
        let (fresh_until, stale_until) = if result.is_ok() {
            (
                now + ACCOUNT_AUTHORITATIVE_SNAPSHOT_TTL,
                now + ACCOUNT_AUTHORITATIVE_SNAPSHOT_STALE_TTL,
            )
        } else {
            let retry_until = now + ACCOUNT_AUTHORITATIVE_SNAPSHOT_FAILURE_RETRY;
            (retry_until, retry_until)
        };
        *snapshot = Some(CachedAuthoritativePoolSnapshot {
            generation,
            pools_by_platform: result
                .as_ref()
                .map(|pools| platform_pool_buckets(pools, |pool| pool.platform))
                .unwrap_or_default(),
            result,
            fresh_until,
            stale_until,
        });
        drop(snapshot);
        self.notify_capacity_state_changed();
        true
    }

    pub(super) fn spawn_authoritative_pool_snapshot_refresh(
        &self,
        generation: u64,
        refresh_guard: OwnedMutexGuard<()>,
    ) {
        let manager = self.clone();
        tokio::spawn(async move {
            manager
                .refresh_authoritative_pool_snapshot(generation, refresh_guard)
                .await;
        });
    }

    pub(super) fn maybe_spawn_authoritative_pool_snapshot_refresh(&self, generation: u64) {
        let Ok(refresh_guard) = self
            .authoritative_pool_snapshot_refresh_lock
            .clone()
            .try_lock_owned()
        else {
            return;
        };
        self.spawn_authoritative_pool_snapshot_refresh(generation, refresh_guard);
    }

    pub(super) fn cached_static_pool_snapshot_for_platform(
        &self,
        platform: Platform,
    ) -> Option<Arc<Vec<AccountEligibility>>> {
        self.cached_static_pool_snapshot_inner(Some(platform))
    }

    fn cached_static_pool_snapshot_inner(
        &self,
        platform: Option<Platform>,
    ) -> Option<Arc<Vec<AccountEligibility>>> {
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.static_pool_snapshot_state_for_platform(generation, platform) {
            Some(CachedStaticPoolSnapshotState::Fresh(pools)) => Some(pools),
            Some(CachedStaticPoolSnapshotState::Stale(pools)) => {
                self.maybe_spawn_static_pool_snapshot_refresh(generation);
                Some(pools)
            }
            None => {
                self.maybe_spawn_static_pool_snapshot_refresh(generation);
                None
            }
        }
    }

    pub(super) fn cached_authoritative_pool_snapshot_for_platform(
        &self,
        platform: Platform,
    ) -> Option<Arc<Vec<Account>>> {
        self.cached_authoritative_pool_snapshot_inner(Some(platform))
    }

    fn cached_authoritative_pool_snapshot_inner(
        &self,
        platform: Option<Platform>,
    ) -> Option<Arc<Vec<Account>>> {
        let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
        match self.cached_authoritative_pool_snapshot_state(generation, platform) {
            Some(CachedAuthoritativePoolSnapshotState::Fresh(Ok(pools))) => Some(pools),
            Some(CachedAuthoritativePoolSnapshotState::Fresh(Err(err))) => {
                tracing::debug!(
                    unavailable_kind = err.kind.as_str(),
                    retry_after_ms = err.retry_after.as_millis() as u64,
                    "账号权威快照当前不可用；本地主路径保持本地调度语义"
                );
                None
            }
            Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) => {
                self.maybe_spawn_authoritative_pool_snapshot_refresh(generation);
                Some(pools)
            }
            None => {
                self.maybe_spawn_authoritative_pool_snapshot_refresh(generation);
                None
            }
        }
    }

    pub(super) async fn refresh_authoritative_pool_snapshot(
        &self,
        generation: u64,
        refresh_guard: OwnedMutexGuard<()>,
    ) {
        let result = match self.selection_breaker.try_begin() {
            Ok(permit) => {
                #[cfg(test)]
                self.authoritative_pool_snapshot_pg_loads
                    .fetch_add(1, Ordering::Relaxed);
                match timeout(
                    self.authoritative_pool_snapshot_query_timeout,
                    self.postgres.list_dispatchable_accounts(),
                )
                .await
                {
                    Ok(Ok(pools)) => {
                        permit.success();
                        Ok(Arc::new(pools))
                    }
                    Ok(Err(_)) => {
                        permit.failure(AccountSelectionFailureKind::PostgresError);
                        Err(AccountSelectionUnavailable {
                            kind: AccountSelectionFailureKind::PostgresError,
                            retry_after: ACCOUNT_SELECTION_RETRY_AFTER,
                        })
                    }
                    Err(_) => {
                        permit.failure(AccountSelectionFailureKind::PostgresTimeout);
                        Err(AccountSelectionUnavailable {
                            kind: AccountSelectionFailureKind::PostgresTimeout,
                            retry_after: ACCOUNT_SELECTION_RETRY_AFTER,
                        })
                    }
                }
            }
            Err(unavailable) => {
                if unavailable.kind == AccountSelectionFailureKind::AdmissionSaturated {
                    self.selection_saturated.fetch_add(1, Ordering::Relaxed);
                }
                Err(unavailable)
            }
        };
        self.publish_authoritative_pool_snapshot(generation, result);
        // Release the refresh lock before waking waiters. A caller that arrived after the snapshot
        // was invalidated could not take the lock and is waiting for this notification; woken
        // with the lock still held, it would find the lock taken again and wait for a
        // notification that never comes, until its wait timeout.
        drop(refresh_guard);
        self.authoritative_pool_snapshot_changed.notify_waiters();
        #[cfg(test)]
        self.wait_at_authoritative_refresh_end_gate().await;
    }

    #[cfg(test)]
    pub(super) fn set_authoritative_refresh_end_gate(
        &self,
        gate: Arc<TestDispatchAfterPrepareGate>,
    ) {
        *self.authoritative_refresh_end_gate.lock() = Some(gate);
    }

    /// Holds a finished refresh before its task returns, as a busy runtime can after the
    /// refresh has woken its waiters. Callers must not depend on this task running again.
    #[cfg(test)]
    pub(super) async fn wait_at_authoritative_refresh_end_gate(&self) {
        let gate = self.authoritative_refresh_end_gate.lock().take();
        if let Some(gate) = gate {
            gate.prepared.wait().await;
            gate.resume.wait().await;
        }
    }

    #[cfg(test)]
    pub(super) async fn load_authoritative_pool_snapshot(
        &self,
    ) -> Result<Arc<Vec<Account>>, AccountSelectionUnavailable> {
        self.load_authoritative_pool_snapshot_inner(None).await
    }

    pub(super) async fn load_authoritative_pool_snapshot_for_platform(
        &self,
        platform: Platform,
    ) -> Result<Arc<Vec<Account>>, AccountSelectionUnavailable> {
        self.load_authoritative_pool_snapshot_inner(Some(platform))
            .await
    }

    async fn load_authoritative_pool_snapshot_inner(
        &self,
        platform: Option<Platform>,
    ) -> Result<Arc<Vec<Account>>, AccountSelectionUnavailable> {
        let deadline = Instant::now() + self.authoritative_pool_snapshot_wait_timeout;
        loop {
            let changed = self.authoritative_pool_snapshot_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();

            let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
            match self.cached_authoritative_pool_snapshot_state(generation, platform) {
                Some(CachedAuthoritativePoolSnapshotState::Fresh(result)) => return result,
                Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) => {
                    self.maybe_spawn_authoritative_pool_snapshot_refresh(generation);
                    return Ok(pools);
                }
                None => {}
            }
            if let Ok(refresh_guard) = self
                .authoritative_pool_snapshot_refresh_lock
                .clone()
                .try_lock_owned()
            {
                let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
                match self.cached_authoritative_pool_snapshot_state(generation, platform) {
                    Some(CachedAuthoritativePoolSnapshotState::Fresh(result)) => return result,
                    Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) => {
                        self.spawn_authoritative_pool_snapshot_refresh(generation, refresh_guard);
                        return Ok(pools);
                    }
                    None => {}
                }
                self.spawn_authoritative_pool_snapshot_refresh(generation, refresh_guard);
            }

            let generation = self.static_pool_snapshot_generation.load(Ordering::Acquire);
            match self.cached_authoritative_pool_snapshot_state(generation, platform) {
                Some(CachedAuthoritativePoolSnapshotState::Fresh(result)) => return result,
                Some(CachedAuthoritativePoolSnapshotState::Stale(pools)) => return Ok(pools),
                None => {}
            }
            if tokio::time::timeout_at(deadline, changed.as_mut())
                .await
                .is_err()
            {
                return Err(AccountSelectionUnavailable {
                    kind: AccountSelectionFailureKind::PostgresTimeout,
                    retry_after: ACCOUNT_SELECTION_RETRY_AFTER,
                });
            }
        }
    }

    #[cfg(test)]
    pub(super) fn authoritative_pool_snapshot_pg_loads_for_test(&self) -> u64 {
        self.authoritative_pool_snapshot_pg_loads
            .load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) async fn load_pool_runtime_snapshot(
        &self,
        pool_id: u64,
        models: &[String],
    ) -> anyhow::Result<PoolRuntimeSnapshot> {
        self.load_pool_runtime_snapshots(Platform::Claude, &[pool_id], models)
            .await?
            .pop()
            .ok_or_else(|| anyhow::anyhow!("Redis returned no account runtime snapshot"))
            .and_then(|runtime| runtime)
    }

    pub(super) async fn load_pool_runtime_snapshots(
        &self,
        platform: Platform,
        pool_ids: &[u64],
        models: &[String],
    ) -> anyhow::Result<Vec<anyhow::Result<PoolRuntimeSnapshot>>> {
        if pool_ids.is_empty() {
            return Ok(Vec::new());
        }
        let requests = pool_ids
            .iter()
            .map(|pool_id| AccountCoordinatorSnapshotRequest {
                pool_id: *pool_id,
                cooldown_keys: account_cooldown_keys(*pool_id, models),
                transient_failure_key: account_transient_failure_key(*pool_id),
                // 质量状态始终随并发/冷却一起读取：它与既有键在同一次 Lua
                // 往返内完成，额外开销只有一个 GET。若改为按开关条件读取，
                // 选择运行态快照的缓存键就要带上开关状态，开关切换会让缓存
                // 失效并在热路径上造成抖动。读取与否和是否参与评分解耦，
                // 由 select_account_candidate 按配置决定。
                quality_key: Some(account_quality_key(*pool_id)),
            })
            .collect::<Vec<_>>();
        let mut epoch_reconciliations = 0usize;
        let coordinators = loop {
            let coordinator_permit = self.coordinator_breaker.try_begin()?;
            let coordination_epoch = match self.account_coordination_epoch().await {
                Ok(epoch) => epoch,
                Err(err) => {
                    self.mark_account_coordinator_probe_required();
                    coordinator_permit.failure(AccountCoordinatorFailureKind::RedisError);
                    return Err(err);
                }
            };
            if coordination_epoch.is_empty() {
                coordinator_permit.failure(AccountCoordinatorFailureKind::RedisError);
                anyhow::bail!("account coordinator epoch is empty");
            }
            match timeout(
                ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT,
                self.redis.account_coordinator_snapshots(
                    platform,
                    &requests,
                    Some(Duration::from_secs(
                        DEFAULT_ACCOUNT_REQUEST_TIMEOUT_SECS.saturating_mul(2),
                    )),
                    &coordination_epoch,
                ),
            )
            .await
            {
                Ok(Ok(coordinators)) => {
                    coordinator_permit.success();
                    break coordinators;
                }
                Ok(Err(err)) => {
                    let guard_state = err
                        .downcast_ref::<AccountCoordinatorGuardError>()
                        .map(|guard| guard.state.clone());
                    if let Some(guard_state) = guard_state {
                        coordinator_permit.success();
                        match guard_state {
                            AccountCoordinatorGuardState::EpochMismatch { .. }
                                if epoch_reconciliations < 3 =>
                            {
                                epoch_reconciliations += 1;
                                self.mark_account_coordinator_probe_required();
                                continue;
                            }
                            state => {
                                return Err(anyhow::Error::new(AccountCoordinatorGuardError {
                                    state,
                                }));
                            }
                        }
                    }
                    self.mark_account_coordinator_probe_required();
                    coordinator_permit.failure(AccountCoordinatorFailureKind::RedisError);
                    return Err(err);
                }
                Err(_) => {
                    self.mark_account_coordinator_probe_required();
                    coordinator_permit.failure(AccountCoordinatorFailureKind::Timeout);
                    return Err(anyhow::anyhow!(
                        "Redis account coordinator snapshot timed out after {}ms",
                        ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT.as_millis()
                    ));
                }
            }
        };
        if coordinators.len() != requests.len() {
            anyhow::bail!("Redis returned an incomplete account coordinator snapshot batch");
        }
        Ok(requests
            .iter()
            .zip(coordinators)
            .map(|(request, coordinator)| {
                decode_pool_runtime_snapshot(
                    request.pool_id,
                    models,
                    &request.cooldown_keys,
                    coordinator,
                )
            })
            .collect())
    }

    pub(super) async fn load_selection_runtime_snapshots(
        &self,
        platform: Platform,
        pool_ids: &[u64],
        models: &[String],
    ) -> anyhow::Result<Vec<anyhow::Result<PoolRuntimeSnapshot>>> {
        let key = SelectionRuntimeSnapshotKey {
            platform,
            pool_ids: pool_ids.to_vec(),
            models: models.to_vec(),
        };
        if let Some(snapshots) = self.cached_selection_runtime_snapshots(&key) {
            return Ok(materialize_selection_runtime_snapshots(snapshots));
        }

        let _refresh = self.selection_runtime_snapshot_refresh_lock.lock().await;
        if let Some(snapshots) = self.cached_selection_runtime_snapshots(&key) {
            return Ok(materialize_selection_runtime_snapshots(snapshots));
        }

        let snapshots = self
            .load_pool_runtime_snapshots(platform, pool_ids, models)
            .await?;
        let cacheable = snapshots
            .into_iter()
            .map(|snapshot| snapshot.map_err(|err| err.to_string()))
            .collect::<Vec<_>>();
        *self.selection_runtime_snapshot.lock() = Some(CachedSelectionRuntimeSnapshot {
            key,
            snapshots: cacheable.clone(),
            expires_at: Instant::now() + ACCOUNT_SELECTION_RUNTIME_SNAPSHOT_TTL,
        });
        Ok(materialize_selection_runtime_snapshots(cacheable))
    }

    pub(super) fn maybe_spawn_selection_runtime_snapshot_refresh(
        &self,
        key: SelectionRuntimeSnapshotKey,
    ) {
        if self.cached_selection_runtime_snapshots(&key).is_some() {
            return;
        }
        let Ok(refresh_guard) = self
            .selection_runtime_snapshot_refresh_lock
            .clone()
            .try_lock_owned()
        else {
            return;
        };
        let manager = self.clone();
        tokio::spawn(async move {
            let _refresh_guard = refresh_guard;
            if manager.cached_selection_runtime_snapshots(&key).is_some() {
                return;
            }
            let snapshots = match manager
                .load_pool_runtime_snapshots(key.platform, &key.pool_ids, &key.models)
                .await
            {
                Ok(snapshots) => snapshots,
                Err(err) => {
                    tracing::debug!(
                        pool_count = key.pool_ids.len(),
                        model_count = key.models.len(),
                        error = %err,
                        "账号运行态后台刷新失败；本地主路径保持本地调度语义"
                    );
                    return;
                }
            };
            let cacheable = snapshots
                .into_iter()
                .map(|snapshot| snapshot.map_err(|err| err.to_string()))
                .collect::<Vec<_>>();
            *manager.selection_runtime_snapshot.lock() = Some(CachedSelectionRuntimeSnapshot {
                key,
                snapshots: cacheable,
                expires_at: Instant::now() + ACCOUNT_SELECTION_RUNTIME_SNAPSHOT_TTL,
            });
        });
    }

    pub(super) fn cached_selection_runtime_snapshots(
        &self,
        key: &SelectionRuntimeSnapshotKey,
    ) -> Option<Vec<Result<PoolRuntimeSnapshot, String>>> {
        let now = Instant::now();
        self.selection_runtime_snapshot
            .lock()
            .as_ref()
            .filter(|cached| &cached.key == key && cached.expires_at > now)
            .map(|cached| cached.snapshots.clone())
    }

    #[cfg(test)]
    pub(super) async fn pool_runtime_snapshot(
        &self,
        pool_id: u64,
    ) -> anyhow::Result<(u32, u32, u64, Option<String>)> {
        let snapshot = self.load_pool_runtime_snapshot(pool_id, &[]).await?;
        Ok((
            snapshot.in_flight,
            snapshot.global_in_flight,
            snapshot.pool_cooldown_remaining_secs,
            snapshot.pool_cooldown_reason,
        ))
    }
}

#[cfg(test)]
mod platform_bucket_tests {
    use super::*;

    #[test]
    fn authoritative_platform_bucket_reuses_all_and_preserves_selection_order() {
        let mut high = crate::dispatch::tests::test_pool("https://example.test", false);
        high.id = 7;
        high.priority = 1;
        let mut low = high.clone();
        low.id = 2;
        low.priority = 9;
        let mut pools = vec![low, high];
        DispatchManager::sort_authoritative_pools(&mut pools);
        let pools = Arc::new(pools);
        let buckets = platform_pool_buckets(&pools, |pool| pool.platform);
        let bucket = buckets.get(&Platform::Claude).unwrap();
        assert!(Arc::ptr_eq(bucket, &pools));
        assert_eq!(
            bucket.iter().map(|pool| pool.id).collect::<Vec<_>>(),
            [7, 2]
        );
        assert!(
            buckets
                .iter()
                .all(|(platform, bucket)| { bucket.iter().all(|pool| pool.platform == *platform) })
        );
    }

    #[test]
    fn eligibility_platform_bucket_reuses_all_and_preserves_id_order() {
        let mut first = crate::dispatch::tests::test_pool("https://example.test", false);
        first.id = 7;
        let mut second = first.clone();
        second.id = 2;
        let mut pools = vec![
            account_eligibility_from_pool(&first),
            account_eligibility_from_pool(&second),
        ];
        DispatchManager::sort_static_pool_eligibility(&mut pools);
        let pools = Arc::new(pools);
        let buckets = platform_pool_buckets(&pools, |pool| pool.platform);
        let bucket = buckets.get(&Platform::Claude).unwrap();
        assert!(Arc::ptr_eq(bucket, &pools));
        assert_eq!(
            bucket.iter().map(|pool| pool.id).collect::<Vec<_>>(),
            [2, 7]
        );
        assert!(
            buckets
                .iter()
                .all(|(platform, bucket)| { bucket.iter().all(|pool| pool.platform == *platform) })
        );
    }

    #[test]
    fn empty_platform_snapshot_has_no_fallback_to_unrelated_pools() {
        let pools: Arc<Vec<Account>> = Arc::new(Vec::new());
        let buckets = platform_pool_buckets(&pools, |pool| pool.platform);
        assert!(buckets.is_empty());
        assert!(buckets.get(&Platform::Claude).is_none());
        assert!(Arc::ptr_eq(
            &empty_authoritative_pool_snapshot(),
            &empty_authoritative_pool_snapshot()
        ));
        assert!(Arc::ptr_eq(
            &empty_static_pool_snapshot(),
            &empty_static_pool_snapshot()
        ));
    }
}
