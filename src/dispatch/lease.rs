//! 调度职责：lease。

use super::*;
use crate::common::contracts::platform::Platform;
use std::sync::atomic::AtomicUsize;

const ACCOUNT_LEASE_TOUCH_INTERVAL_SECS: u64 = 30;

pub(super) const ACCOUNT_LEASE_MAX_AGE_SECS: u64 = DEFAULT_ACCOUNT_REQUEST_TIMEOUT_SECS * 2;

const ACCOUNT_LEASE_HEARTBEAT_RETRY_MILLIS: u64 = 250;

pub(super) const ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT: usize = 64;

pub(super) const ACCOUNT_RELEASE_BATCH_SIZE: usize = 256;

pub(super) const ACCOUNT_RELEASE_CAPACITY: usize = 65_536;

const ACCOUNT_RELEASE_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

const ACCOUNT_DISPATCH_FENCE_TIMEOUT: Duration = Duration::from_millis(500);

const ACCOUNT_DISPATCH_FENCE_SHARED_WAIT_TIMEOUT: Duration = Duration::from_millis(600);

pub(super) const LOCAL_ACCOUNT_GATE_SHARDS: usize = 32;
pub(super) type LocalAccountConcurrencyGates =
    [SyncMutex<HashMap<u64, Arc<LocalConcurrencyGate>>>; LOCAL_ACCOUNT_GATE_SHARDS];

#[derive(Default)]
pub(super) struct LocalConcurrencyGate {
    in_flight: AtomicUsize,
}

impl LocalConcurrencyGate {
    pub(super) fn try_acquire(self: &Arc<Self>, limit: usize) -> Option<LocalConcurrencyPermit> {
        try_acquire_local_concurrency(self, limit, None, None)
    }

    pub(super) fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }
}

pub(super) struct LocalConcurrencyPermit {
    gate: Arc<LocalConcurrencyGate>,
    account_gates: Option<Arc<LocalAccountConcurrencyGates>>,
    pool_id: Option<u64>,
}

impl Drop for LocalConcurrencyPermit {
    fn drop(&mut self) {
        self.gate.in_flight.fetch_sub(1, Ordering::AcqRel);
        if self.gate.in_flight() != 0 {
            return;
        }
        let (Some(gates), Some(pool_id)) = (&self.account_gates, self.pool_id) else {
            return;
        };
        let mut shard = gates[local_account_gate_shard(pool_id)].lock();
        if shard
            .get(&pool_id)
            .is_some_and(|current| Arc::ptr_eq(current, &self.gate) && self.gate.in_flight() == 0)
        {
            shard.remove(&pool_id);
        }
    }
}

fn new_local_concurrency_permit(
    gate: &Arc<LocalConcurrencyGate>,
    account_gates: Option<Arc<LocalAccountConcurrencyGates>>,
    pool_id: Option<u64>,
) -> LocalConcurrencyPermit {
    LocalConcurrencyPermit {
        gate: gate.clone(),
        account_gates,
        pool_id,
    }
}

pub(super) fn try_acquire_local_concurrency(
    gate: &Arc<LocalConcurrencyGate>,
    limit: usize,
    account_gates: Option<Arc<LocalAccountConcurrencyGates>>,
    pool_id: Option<u64>,
) -> Option<LocalConcurrencyPermit> {
    let limit = limit.max(1);
    let mut in_flight = gate.in_flight.load(Ordering::Acquire);
    loop {
        if in_flight >= limit {
            return None;
        }
        match gate.in_flight.compare_exchange_weak(
            in_flight,
            in_flight + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                return Some(new_local_concurrency_permit(gate, account_gates, pool_id));
            }
            Err(current) => in_flight = current,
        }
    }
}

pub(super) fn local_account_gate_shard(pool_id: u64) -> usize {
    (pool_id as usize) % LOCAL_ACCOUNT_GATE_SHARDS
}

pub(super) struct AccountLease {
    pub(super) platform: Platform,
    pub(super) manager: DispatchManager,
    pub(super) pool_id: u64,
    pub(super) lease_id: String,
    pub(super) coordination_epoch: String,
    pub(super) state: AccountLeaseState,
    pub(super) max_age: Duration,
    pub(super) heartbeat: Option<AccountLeaseHeartbeat>,
    pub(super) release_dispatcher_permit: Option<OwnedSemaphorePermit>,
    pub(super) _local_account_permit: Option<LocalConcurrencyPermit>,
    pub(super) _local_global_permit: Option<LocalConcurrencyPermit>,
    pub(super) _in_flight_observation: InFlightObservation,
}

pub(crate) struct InFlightObservation(Arc<DispatchCounters>);

impl InFlightObservation {
    pub(crate) fn new(counters: Arc<DispatchCounters>) -> Self {
        counters.in_flight.fetch_add(1, Ordering::Relaxed);
        Self(counters)
    }
}

impl Drop for InFlightObservation {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) struct AccountLeaseHeartbeat {
    pub(super) state: Arc<AccountLeaseHeartbeatState>,
    pub(super) task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
pub(super) struct AccountLeaseHeartbeatState {
    pub(super) lost: AtomicBool,
    pub(super) attempts: AtomicU64,
    pub(super) failures: AtomicU64,
    lost_notify: Notify,
}

impl AccountLeaseHeartbeatState {
    fn mark_lost(&self) {
        if !self.lost.swap(true, Ordering::AcqRel) {
            self.lost_notify.notify_waiters();
        }
    }

    pub(super) async fn wait_until_lost(&self) {
        loop {
            if self.lost.load(Ordering::Acquire) {
                return;
            }
            let notified = self.lost_notify.notified();
            if self.lost.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

impl AccountLeaseHeartbeat {
    pub(super) fn spawn(
        manager: DispatchManager,
        platform: Platform,
        pool_id: u64,
        lease_id: String,
        coordination_epoch: String,
        max_age: Duration,
    ) -> Self {
        let state = Arc::new(AccountLeaseHeartbeatState::default());
        let task_state = state.clone();
        let task = tokio::spawn(async move {
            run_account_lease_heartbeat(
                manager,
                platform,
                pool_id,
                lease_id,
                coordination_epoch,
                max_age,
                task_state,
            )
            .await;
        });
        Self { state, task }
    }

    pub(super) async fn wait_until_lost(&self) {
        self.state.wait_until_lost().await;
    }

    pub(super) fn stop(self) {
        self.task.abort();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccountLeaseState {
    Pending,
    Confirmed,
    DegradedFallbackLocal,
    Disarmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum AccountLeaseReleaseKind {
    Pending,
    Confirmed,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct AccountReleaseIntent {
    pub(super) platform: Platform,
    pub(super) pool_id: u64,
    pub(super) lease_id: String,
    pub(super) release_kind: AccountLeaseReleaseKind,
}

#[derive(Default)]
pub(super) struct AccountReleaseDispatcherState {
    pub(super) pending: HashMap<AccountReleaseIntent, AccountPendingRelease>,
    pub(super) order: VecDeque<AccountReleaseIntent>,
    pub(super) system_failures: u32,
    pub(super) system_retry_at: Option<Instant>,
    pub(super) worker_running: bool,
}

pub(super) struct AccountPendingRelease {
    pub(super) _permit: OwnedSemaphorePermit,
    pub(super) _local_account_permit: Option<LocalConcurrencyPermit>,
    pub(super) _local_global_permit: Option<LocalConcurrencyPermit>,
    pub(super) failures: u32,
    pub(super) next_attempt_at: Instant,
}

impl AccountReleaseDispatcherState {
    pub(super) fn next_ready_batch(
        &mut self,
        now: Instant,
        limit: usize,
    ) -> (Vec<AccountReleaseIntent>, Option<Instant>) {
        if let Some(retry_at) = self.system_retry_at {
            if retry_at > now {
                return (Vec::new(), Some(retry_at));
            }
            self.system_retry_at = None;
        }
        let candidates = self.order.len();
        let mut batch = Vec::with_capacity(limit);
        let mut next_attempt_at: Option<Instant> = None;
        for _ in 0..candidates {
            if batch.len() >= limit {
                break;
            }
            let Some(intent) = self.order.pop_front() else {
                break;
            };
            if let Some(next_attempt) = self
                .pending
                .get(&intent)
                .map(|pending| pending.next_attempt_at)
            {
                self.order.push_back(intent.clone());
                if next_attempt <= now {
                    batch.push(intent);
                } else {
                    next_attempt_at = Some(
                        next_attempt_at
                            .map(|next| next.min(next_attempt))
                            .unwrap_or(next_attempt),
                    );
                }
            }
        }
        (batch, next_attempt_at)
    }
}

#[derive(Debug, Default)]
pub(super) struct AccountReleaseDispatcherStats {
    pub(super) enqueued: AtomicU64,
    pub(super) deduplicated: AtomicU64,
    pub(super) completed: AtomicU64,
    pub(super) retries: AtomicU64,
    pub(super) worker_starts: AtomicU64,
    spawn_failures: AtomicU64,
}

pub(super) struct AccountReleaseDispatcher {
    pub(super) redis: Arc<RedisStore>,
    pub(super) capacity_signals: Arc<HashMap<Platform, Arc<CapacitySignal>>>,
    pub(super) selection_runtime_snapshot: Arc<SyncMutex<Option<CachedSelectionRuntimeSnapshot>>>,
    pub(super) capacity: Arc<Semaphore>,
    drained_notify: Notify,
    work_notify: Notify,
    pub(super) state: SyncMutex<AccountReleaseDispatcherState>,
    pub(super) stats: AccountReleaseDispatcherStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountReleaseDrainReport {
    pub drained: bool,
    pub pending: usize,
    pub enqueued: u64,
    pub completed: u64,
    pub retries: u64,
    pub worker_starts: u64,
    pub spawn_failures: u64,
}

impl AccountReleaseDispatcher {
    pub(super) fn new(
        redis: Arc<RedisStore>,
        capacity_signals: Arc<HashMap<Platform, Arc<CapacitySignal>>>,
        selection_runtime_snapshot: Arc<SyncMutex<Option<CachedSelectionRuntimeSnapshot>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            redis,
            capacity_signals,
            selection_runtime_snapshot,
            capacity: Arc::new(Semaphore::new(ACCOUNT_RELEASE_CAPACITY)),
            drained_notify: Notify::new(),
            work_notify: Notify::new(),
            state: SyncMutex::new(AccountReleaseDispatcherState::default()),
            stats: AccountReleaseDispatcherStats::default(),
        })
    }

    pub(super) fn try_reserve(&self) -> Option<OwnedSemaphorePermit> {
        self.capacity.clone().try_acquire_owned().ok()
    }

    pub(super) fn enqueue(
        self: &Arc<Self>,
        intent: AccountReleaseIntent,
        permit: OwnedSemaphorePermit,
        local_account_permit: Option<LocalConcurrencyPermit>,
        local_global_permit: Option<LocalConcurrencyPermit>,
    ) {
        let should_start = {
            let mut state = self.state.lock();
            if state.pending.contains_key(&intent) {
                self.stats.deduplicated.fetch_add(1, Ordering::Relaxed);
            } else {
                state.order.push_back(intent.clone());
                state.pending.insert(
                    intent,
                    AccountPendingRelease {
                        _permit: permit,
                        _local_account_permit: local_account_permit,
                        _local_global_permit: local_global_permit,
                        failures: 0,
                        next_attempt_at: Instant::now(),
                    },
                );
                self.stats.enqueued.fetch_add(1, Ordering::Relaxed);
            }
            if state.worker_running {
                false
            } else {
                state.worker_running = true;
                true
            }
        };
        if !should_start {
            self.work_notify.notify_one();
            return;
        }

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.state.lock().worker_running = false;
            let failures = self.stats.spawn_failures.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::warn!(
                failures,
                pending = self.pending_len(),
                "账号 Redis release worker 无可用 Tokio runtime，lease 将保留到 TTL 回收"
            );
            return;
        };
        self.stats.worker_starts.fetch_add(1, Ordering::Relaxed);
        let dispatcher = self.clone();
        handle.spawn(async move {
            dispatcher.run().await;
        });
    }

    async fn run(self: Arc<Self>) {
        loop {
            let work_available = self.work_notify.notified();
            tokio::pin!(work_available);
            work_available.as_mut().enable();
            let (batch, next_attempt_at) = {
                let mut state = self.state.lock();
                if state.pending.is_empty() {
                    state.order.clear();
                    state.worker_running = false;
                    self.drained_notify.notify_waiters();
                    return;
                }
                state.next_ready_batch(Instant::now(), ACCOUNT_RELEASE_BATCH_SIZE)
            };
            if batch.is_empty() {
                match next_attempt_at {
                    Some(next_attempt_at) => {
                        tokio::select! {
                            _ = tokio::time::sleep_until(next_attempt_at) => {}
                            _ = work_available.as_mut() => {}
                        }
                    }
                    None => tokio::task::yield_now().await,
                }
                continue;
            }
            let requests = batch
                .iter()
                .map(|intent| AccountLeaseReleaseRequest {
                    platform: intent.platform,
                    pool_id: intent.pool_id,
                    lease_id: intent.lease_id.clone(),
                    pending: intent.release_kind == AccountLeaseReleaseKind::Pending,
                })
                .collect::<Vec<_>>();
            let result = timeout(
                ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT,
                self.redis.release_account_leases_batch(&requests),
            )
            .await;

            let mut completed = 0usize;
            let mut released_capacity: HashMap<Platform, usize> = HashMap::new();
            let batch_response_valid = match result {
                Ok(Ok(results)) if results.len() == batch.len() => {
                    let mut state = self.state.lock();
                    for (intent, result) in batch.iter().zip(results) {
                        if result.completed
                            && let Some(pending) = state.pending.remove(intent)
                        {
                            completed += 1;
                            if result.removed || pending._local_account_permit.is_some() {
                                *released_capacity.entry(intent.platform).or_default() += 1;
                            }
                        }
                    }
                    state.system_failures = 0;
                    state.system_retry_at = None;
                    true
                }
                Ok(Ok(_)) | Ok(Err(_)) | Err(_) => false,
            };
            let mut failed = 0usize;
            {
                let mut state = self.state.lock();
                if batch_response_valid {
                    for intent in &batch {
                        if let Some(pending) = state.pending.get_mut(intent) {
                            failed += 1;
                            pending.failures = pending.failures.saturating_add(1);
                            pending.next_attempt_at = Instant::now()
                                + external_release_retry_delay(pending.failures, intent);
                        }
                    }
                } else {
                    failed = batch.len();
                    state.system_failures = state.system_failures.saturating_add(1);
                    state.system_retry_at = Some(
                        Instant::now() + external_release_system_retry_delay(state.system_failures),
                    );
                }
            }
            if completed > 0 {
                self.stats
                    .completed
                    .fetch_add(completed as u64, Ordering::Relaxed);
                self.selection_runtime_snapshot.lock().take();
            }
            for (platform, credits) in released_capacity {
                self.capacity_signals
                    .get(&platform)
                    .expect("registered platform capacity signal")
                    .capacity_released(credits);
            }
            if failed == 0 {
                tokio::task::yield_now().await;
                continue;
            }

            let retries = self.stats.retries.fetch_add(1, Ordering::Relaxed) + 1;
            if retries == 1 || retries.is_power_of_two() {
                tracing::warn!(
                    retries,
                    pending = self.pending_len(),
                    batch_size = batch.len(),
                    completed,
                    failed,
                    "账号 Redis release 批处理未完整完成，保留 intent 并重试"
                );
            }
        }
    }

    pub(super) fn pending_len(&self) -> usize {
        self.state.lock().pending.len()
    }

    fn is_drained(&self) -> bool {
        let state = self.state.lock();
        state.pending.is_empty() && !state.worker_running
    }

    pub(super) async fn drain(&self, drain_timeout: Duration) -> AccountReleaseDrainReport {
        let deadline = Instant::now() + drain_timeout;
        let drained = loop {
            if self.is_drained() {
                break true;
            }
            let notified = self.drained_notify.notified();
            if self.is_drained() {
                break true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break self.is_drained();
            }
        };
        AccountReleaseDrainReport {
            drained,
            pending: self.pending_len(),
            enqueued: self.stats.enqueued.load(Ordering::Relaxed),
            completed: self.stats.completed.load(Ordering::Relaxed),
            retries: self.stats.retries.load(Ordering::Relaxed),
            worker_starts: self.stats.worker_starts.load(Ordering::Relaxed),
            spawn_failures: self.stats.spawn_failures.load(Ordering::Relaxed),
        }
    }
}

impl AccountLease {
    pub(super) fn pending(
        manager: DispatchManager,
        platform: Platform,
        pool_id: u64,
        lease_id: String,
        coordination_epoch: String,
        max_age: Duration,
        release_dispatcher_permit: OwnedSemaphorePermit,
        local_account_permit: LocalConcurrencyPermit,
        local_global_permit: Option<LocalConcurrencyPermit>,
    ) -> Self {
        Self {
            _in_flight_observation: InFlightObservation::new(manager.dispatch_counters.clone()),
            manager,
            platform,
            pool_id,
            lease_id,
            coordination_epoch,
            state: AccountLeaseState::Pending,
            max_age,
            heartbeat: None,
            release_dispatcher_permit: Some(release_dispatcher_permit),
            _local_account_permit: Some(local_account_permit),
            _local_global_permit: local_global_permit,
        }
    }

    fn degraded_fallback_local(
        manager: DispatchManager,
        platform: Platform,
        pool_id: u64,
        lease_id: String,
        local_account_permit: LocalConcurrencyPermit,
        local_global_permit: Option<LocalConcurrencyPermit>,
    ) -> Self {
        Self {
            _in_flight_observation: InFlightObservation::new(manager.dispatch_counters.clone()),
            manager,
            platform,
            pool_id,
            lease_id,
            coordination_epoch: "degraded-fallback-local".to_string(),
            state: AccountLeaseState::DegradedFallbackLocal,
            max_age: Duration::from_secs(ACCOUNT_LEASE_MAX_AGE_SECS),
            heartbeat: None,
            release_dispatcher_permit: None,
            _local_account_permit: Some(local_account_permit),
            _local_global_permit: local_global_permit,
        }
    }

    pub(super) fn disarm(mut self) {
        self.state = AccountLeaseState::Disarmed;
    }

    fn confirm(&mut self) {
        debug_assert_eq!(self.state, AccountLeaseState::Pending);
        self.state = AccountLeaseState::Confirmed;
        self.manager.invalidate_account_runtime_capacity_state();
        self.heartbeat = Some(AccountLeaseHeartbeat::spawn(
            self.manager.clone(),
            self.platform,
            self.pool_id,
            self.lease_id.clone(),
            self.coordination_epoch.clone(),
            self.max_age,
        ));
    }

    pub(super) async fn wait_until_lost(&self) {
        match self.heartbeat.as_ref() {
            Some(heartbeat) => heartbeat.wait_until_lost().await,
            None => std::future::pending().await,
        }
    }
}

impl Drop for AccountLease {
    fn drop(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.stop();
        }
        let release_kind = match self.state {
            AccountLeaseState::Pending => AccountLeaseReleaseKind::Pending,
            AccountLeaseState::Confirmed => AccountLeaseReleaseKind::Confirmed,
            AccountLeaseState::DegradedFallbackLocal => {
                self.release_local_capacity_permits();
                self.manager.invalidate_account_runtime_capacity_state();
                self.manager
                    .capacity_signal(self.platform)
                    .capacity_released(1);
                return;
            }
            AccountLeaseState::Disarmed => {
                if self.release_local_capacity_permits() {
                    self.manager.invalidate_account_runtime_capacity_state();
                    self.manager
                        .capacity_signal(self.platform)
                        .capacity_released(1);
                }
                return;
            }
        };
        self.manager.invalidate_account_runtime_capacity_state();
        let release_permit = self
            .release_dispatcher_permit
            .take()
            .expect("armed account lease must retain release capacity");
        release_account_lease_reliably(
            self.manager.clone(),
            self.platform,
            self.pool_id,
            self.lease_id.clone(),
            release_kind,
            release_permit,
            self._local_account_permit.take(),
            self._local_global_permit.take(),
        );
    }
}

impl AccountLease {
    fn release_local_capacity_permits(&mut self) -> bool {
        let local_account_permit = self._local_account_permit.take();
        let Some(permit) = local_account_permit else {
            drop(self._local_global_permit.take());
            return false;
        };
        drop(permit);
        drop(self._local_global_permit.take());
        true
    }
}

async fn run_account_lease_heartbeat(
    manager: DispatchManager,
    platform: Platform,
    pool_id: u64,
    lease_id: String,
    coordination_epoch: String,
    max_age: Duration,
    state: Arc<AccountLeaseHeartbeatState>,
) {
    let max_age_ms = max_age.as_millis().max(300) as u64;
    let interval = Duration::from_millis(
        (max_age_ms / 3)
            .clamp(100, ACCOUNT_LEASE_TOUCH_INTERVAL_SECS * 1_000)
            .min(max_age_ms / 2),
    );
    let operation_timeout = Duration::from_millis((max_age_ms / 4).clamp(
        50,
        ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT.as_millis() as u64,
    ));
    let loss_after = max_age.saturating_sub(operation_timeout).max(interval);
    let retry_delay = Duration::from_millis(ACCOUNT_LEASE_HEARTBEAT_RETRY_MILLIS)
        .min(interval)
        .max(Duration::from_millis(50));
    let retry_cap = interval.min(Duration::from_secs(30)).max(retry_delay);
    let lease_ttl_secs = max_age.as_secs().saturating_mul(2).max(1) as usize;
    let mut last_success = Instant::now();
    let mut delay = interval;
    let mut consecutive_failures = 0u32;

    loop {
        let loss_deadline = last_success + loss_after;
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = tokio::time::sleep_until(loss_deadline) => {
                state.mark_lost();
                tracing::warn!(
                    pool_id,
                    heartbeat_attempts = state.attempts.load(Ordering::Relaxed),
                    heartbeat_failures = state.failures.load(Ordering::Relaxed),
                    "账号 Redis lease heartbeat 到达 prune 安全截止时间，中止当前上游响应"
                );
                return;
            }
        }
        state.attempts.fetch_add(1, Ordering::Relaxed);
        let touch = tokio::select! {
            touch = timeout(
                operation_timeout,
                manager.touch_pool(
                    platform,
                    pool_id,
                    &lease_id,
                    lease_ttl_secs,
                    &coordination_epoch,
                ),
            ) => touch,
            _ = tokio::time::sleep_until(loss_deadline) => {
                state.mark_lost();
                tracing::warn!(
                    pool_id,
                    heartbeat_attempts = state.attempts.load(Ordering::Relaxed),
                    heartbeat_failures = state.failures.load(Ordering::Relaxed),
                    "账号 Redis lease heartbeat 操作未在 prune 安全截止时间前完成，中止当前上游响应"
                );
                return;
            }
        };
        match touch {
            Ok(Ok(true)) => {
                last_success = Instant::now();
                delay = interval;
                consecutive_failures = 0;
            }
            Ok(Ok(false)) => {
                state.failures.fetch_add(1, Ordering::Relaxed);
                state.mark_lost();
                tracing::warn!(
                    pool_id,
                    "账号 Redis lease heartbeat 发现 lease 已丢失，中止当前上游响应"
                );
                return;
            }
            Ok(Err(_)) | Err(_) => {
                state.failures.fetch_add(1, Ordering::Relaxed);
                if Instant::now() >= loss_deadline {
                    state.mark_lost();
                    tracing::warn!(
                        pool_id,
                        heartbeat_attempts = state.attempts.load(Ordering::Relaxed),
                        heartbeat_failures = state.failures.load(Ordering::Relaxed),
                        "账号 Redis lease heartbeat 在 prune 安全期限前未恢复，中止当前上游响应"
                    );
                    return;
                }
                consecutive_failures = consecutive_failures.saturating_add(1);
                let multiplier = 1u32
                    .checked_shl(consecutive_failures.saturating_sub(1).min(16))
                    .unwrap_or(u32::MAX);
                delay = retry_delay.saturating_mul(multiplier).min(retry_cap);
            }
        }
    }
}

fn release_account_lease_reliably(
    manager: DispatchManager,
    platform: Platform,
    pool_id: u64,
    lease_id: String,
    release_kind: AccountLeaseReleaseKind,
    release_permit: OwnedSemaphorePermit,
    local_account_permit: Option<LocalConcurrencyPermit>,
    local_global_permit: Option<LocalConcurrencyPermit>,
) {
    manager.release_dispatcher.enqueue(
        AccountReleaseIntent {
            platform,
            pool_id,
            lease_id,
            release_kind,
        },
        release_permit,
        local_account_permit,
        local_global_permit,
    );
}

async fn release_account_queue_lease_with_retry(
    manager: DispatchManager,
    platform: Platform,
    lease_id: String,
    attempts: usize,
) -> anyhow::Result<bool> {
    let attempts = attempts.max(1);
    let mut last_error = None;
    for attempt in 0..attempts {
        match timeout(
            ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT,
            manager
                .redis
                .leave_account_dispatch_queue(platform, &lease_id),
        )
        .await
        {
            Ok(Ok(removed)) => return Ok(removed),
            Ok(Err(err)) => last_error = Some(err),
            Err(_) => {
                last_error = Some(anyhow::anyhow!(
                    "Redis account queue release timed out after {}ms",
                    ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT.as_millis()
                ));
            }
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(ACCOUNT_QUEUE_REDIS_RETRY_DELAY).await;
        }
    }
    Err(last_error.expect("at least one account queue release attempt must run"))
}

pub(super) fn release_account_queue_lease_reliably(
    manager: DispatchManager,
    platform: Platform,
    lease_id: String,
) {
    let fallback_manager = manager.clone();
    let fallback_lease_id = lease_id.clone();
    let admitted = spawn_critical_storage_task("释放账号 Redis 调度排队 lease", async move {
        release_account_queue_lease_with_retry(manager, platform, lease_id, 2)
            .await
            .map(|_| ())
    });
    if admitted {
        return;
    }
    spawn_external_release_fallback(
        "关键队列拒绝后异步释放账号 Redis 调度排队 lease",
        async move {
            release_account_queue_lease_with_retry(fallback_manager, platform, fallback_lease_id, 2)
                .await
                .map(|_| ())
        },
    );
}

static ACCOUNT_RELEASE_FALLBACK_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();

pub(super) static ACCOUNT_RELEASE_FALLBACK_ACCEPTED: AtomicU64 = AtomicU64::new(0);

pub(super) static ACCOUNT_RELEASE_FALLBACK_REJECTED: AtomicU64 = AtomicU64::new(0);

pub(super) static ACCOUNT_RELEASE_FALLBACK_FINISHED: AtomicU64 = AtomicU64::new(0);

pub(super) fn account_release_fallback_semaphore() -> Arc<Semaphore> {
    ACCOUNT_RELEASE_FALLBACK_SEMAPHORE
        .get_or_init(|| Arc::new(Semaphore::new(ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT)))
        .clone()
}

fn record_external_release_fallback_rejection(description: &'static str, reason: &'static str) {
    let rejected = ACCOUNT_RELEASE_FALLBACK_REJECTED.fetch_add(1, Ordering::Relaxed) + 1;
    if rejected == 1 || rejected.is_power_of_two() {
        tracing::warn!(
            description,
            reason,
            rejected,
            max_in_flight = ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT,
            "账号 Redis release fallback 已饱和，剩余 lease 将由 TTL 回收"
        );
    }
}

pub(super) fn spawn_external_release_fallback(
    description: &'static str,
    future: impl Future<Output = anyhow::Result<()>> + Send + 'static,
) -> bool {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        record_external_release_fallback_rejection(description, "runtime_unavailable");
        return false;
    };
    let Ok(permit) = account_release_fallback_semaphore().try_acquire_owned() else {
        record_external_release_fallback_rejection(description, "fallback_saturated");
        return false;
    };
    ACCOUNT_RELEASE_FALLBACK_ACCEPTED.fetch_add(1, Ordering::Relaxed);
    handle.spawn(async move {
        if let Err(err) = future.await {
            tracing::error!(description, error = %err, "账号 Redis release 有界重试失败，将由 TTL 回收");
        }
        // Return the admission permit before publishing completion. Tests and
        // operational gauges use the completion counter as the point at which
        // the fallback slot is reusable; keeping the permit alive through the
        // counter update creates a one-tick race where `finished == accepted`
        // but one semaphore permit is still held.
        drop(permit);
        ACCOUNT_RELEASE_FALLBACK_FINISHED.fetch_add(1, Ordering::Release);
    });
    true
}

pub(super) enum PoolAcquireResult {
    Acquired(AccountLease),
    Unavailable(PoolAcquireUnavailable),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PoolDispatchFenceResult {
    Current,
    Changed,
    CoordinatorUnavailable(AccountSelectionUnavailable),
}

pub(super) struct PoolDispatchFenceFlight {
    pub(super) result: SyncMutex<Option<PoolDispatchFenceResult>>,
    pub(super) ready: Notify,
}

impl PoolDispatchFenceFlight {
    pub(super) fn new() -> Self {
        Self {
            result: SyncMutex::new(None),
            ready: Notify::new(),
        }
    }

    fn complete(&self, result: PoolDispatchFenceResult) {
        *self.result.lock() = Some(result);
        self.ready.notify_waiters();
    }

    pub(super) async fn wait(&self) -> PoolDispatchFenceResult {
        loop {
            if let Some(result) = *self.result.lock() {
                return result;
            }
            let notified = self.ready.notified();
            if let Some(result) = *self.result.lock() {
                return result;
            }
            notified.await;
        }
    }
}

/// 调度使用的当前时间（epoch 毫秒）。
pub(super) fn account_now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub(super) async fn account_lease_lost(lease: Option<&AccountLease>) {
    match lease {
        Some(lease) => lease.wait_until_lost().await,
        None => std::future::pending().await,
    }
}

pub(super) fn deterministic_duration_jitter(base: Duration, percent: u8, seed: u64) -> Duration {
    let percent = percent.min(50) as u128;
    if percent == 0 {
        return base.max(Duration::from_millis(1));
    }
    let base_millis = base.as_millis().max(1);
    let spread = (base_millis.saturating_mul(percent) / 100).max(1);
    let slots = spread.saturating_mul(2).saturating_add(1);
    let mixed = seed
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ seed.rotate_left(27);
    let offset = (mixed as u128 % slots) as i128 - spread as i128;
    let jittered = (base_millis as i128 + offset).max(1) as u128;
    Duration::from_millis(jittered.min(u64::MAX as u128) as u64)
}

fn external_release_retry_delay(failures: u32, intent: &AccountReleaseIntent) -> Duration {
    let multiplier = 1u32
        .checked_shl(failures.saturating_sub(1).min(16))
        .unwrap_or(u32::MAX);
    let base = ACCOUNT_QUEUE_REDIS_RETRY_DELAY
        .saturating_mul(multiplier)
        .min(ACCOUNT_RELEASE_RETRY_MAX_DELAY);
    let seed = intent.pool_id
        ^ ((intent.lease_id.len() as u64) << 32)
        ^ u64::from(failures)
        ^ match intent.release_kind {
            AccountLeaseReleaseKind::Pending => 0x5045_4e44_494e_47,
            AccountLeaseReleaseKind::Confirmed => 0x434f_4e46_4952_4d,
        };
    deterministic_duration_jitter(base, 10, seed)
}

fn external_release_system_retry_delay(failures: u32) -> Duration {
    let multiplier = 1u32
        .checked_shl(failures.saturating_sub(1).min(16))
        .unwrap_or(u32::MAX);
    ACCOUNT_QUEUE_REDIS_RETRY_DELAY
        .saturating_mul(multiplier)
        .min(ACCOUNT_RELEASE_RETRY_MAX_DELAY)
}

impl DispatchManager {
    pub async fn drain_release_intents(
        &self,
        drain_timeout: Duration,
    ) -> AccountReleaseDrainReport {
        self.release_dispatcher.drain(drain_timeout).await
    }

    pub(super) async fn acquire_pool_for_route(
        &self,
        pool: &Account,
        config: &AccountsConfig,
        route: &DispatchRequest,
    ) -> PoolAcquireResult {
        if pool.platform != route.ctx.facts.platform {
            return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                reason: PoolCapacityWaitReason::Full,
                wait_for: None,
                exclude_pool_for_reselect: true,
                detail: "account_platform_mismatch",
            });
        }
        let model_cooldown_candidates = route.model_cooldown_candidates();
        self.acquire_pool_with_model_cooldowns(pool, config, &model_cooldown_candidates)
            .await
    }

    pub(super) fn acquire_degraded_fallback_local_pool(
        &self,
        pool: &Account,
        config: &AccountsConfig,
    ) -> PoolAcquireResult {
        match self.try_acquire_local_capacity_permits(pool, config) {
            Ok((local_account_permit, local_global_permit)) => {
                PoolAcquireResult::Acquired(AccountLease::degraded_fallback_local(
                    self.clone(),
                    pool.platform,
                    pool.id,
                    uuid::Uuid::new_v4().to_string(),
                    local_account_permit,
                    local_global_permit,
                ))
            }
            Err(unavailable) => PoolAcquireResult::Unavailable(unavailable),
        }
    }

    fn try_acquire_local_capacity_permits(
        &self,
        pool: &Account,
        config: &AccountsConfig,
    ) -> Result<(LocalConcurrencyPermit, Option<LocalConcurrencyPermit>), PoolAcquireUnavailable>
    {
        let global_limit = config.effective_global_max_concurrent_requests(pool.platform);
        let gate = self
            .local_global_concurrency_gates
            .get(&pool.platform)
            .expect("every supported platform has a local concurrency gate");
        let local_global_permit = Some(
            try_acquire_local_concurrency(
                gate,
                if global_limit == 0 {
                    usize::MAX
                } else {
                    global_limit as usize
                },
                None,
                None,
            )
            .ok_or(PoolAcquireUnavailable {
                reason: PoolCapacityWaitReason::Full,
                wait_for: None,
                exclude_pool_for_reselect: false,
                detail: "local_global_capacity_full",
            })?,
        );

        let local_account_permit = {
            let mut gates =
                self.local_account_concurrency_gates[local_account_gate_shard(pool.id)].lock();
            let gate = gates
                .entry(pool.id)
                .or_insert_with(|| Arc::new(LocalConcurrencyGate::default()));
            match try_acquire_local_concurrency(
                gate,
                pool.max_concurrent_requests.max(1) as usize,
                Some(self.local_account_concurrency_gates.clone()),
                Some(pool.id),
            ) {
                Some(permit) => permit,
                None => {
                    drop(local_global_permit);
                    return Err(PoolAcquireUnavailable {
                        reason: PoolCapacityWaitReason::Full,
                        wait_for: None,
                        exclude_pool_for_reselect: true,
                        detail: "local_account_capacity_full",
                    });
                }
            }
        };

        Ok((local_account_permit, local_global_permit))
    }

    pub(super) fn validate_pool_dispatch_fence(
        &self,
        pool: &Account,
    ) -> impl Future<Output = PoolDispatchFenceResult> + Send + 'static {
        let key = (pool.id, pool.revision);
        let (flight, start_query) = {
            let mut flights = self.dispatch_fence_flights.lock();
            match flights.get(&key) {
                Some(flight) => (flight.clone(), false),
                None => {
                    let flight = Arc::new(PoolDispatchFenceFlight::new());
                    flights.insert(key, flight.clone());
                    (flight, true)
                }
            }
        };
        if start_query {
            let manager = self.clone();
            let query_flight = flight.clone();
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                let result = manager.query_pool_dispatch_fence(key.0, key.1).await;
                {
                    let mut flights = manager.dispatch_fence_flights.lock();
                    if flights
                        .get(&key)
                        .is_some_and(|current| Arc::ptr_eq(current, &query_flight))
                    {
                        flights.remove(&key);
                    }
                }
                query_flight.complete(result);
            });
        }
        async move {
            match timeout(ACCOUNT_DISPATCH_FENCE_SHARED_WAIT_TIMEOUT, flight.wait()).await {
                Ok(result) => result,
                Err(_) => {
                    PoolDispatchFenceResult::CoordinatorUnavailable(AccountSelectionUnavailable {
                        kind: AccountSelectionFailureKind::PostgresTimeout,
                        retry_after: ACCOUNT_SELECTION_RETRY_AFTER,
                    })
                }
            }
        }
    }

    pub(super) async fn query_pool_dispatch_fence(
        &self,
        pool_id: u64,
        revision: u64,
    ) -> PoolDispatchFenceResult {
        let permit = match self.selection_breaker.try_begin() {
            Ok(permit) => permit,
            Err(unavailable) => {
                if unavailable.kind == AccountSelectionFailureKind::AdmissionSaturated {
                    self.selection_saturated.fetch_add(1, Ordering::Relaxed);
                }
                return PoolDispatchFenceResult::CoordinatorUnavailable(unavailable);
            }
        };
        #[cfg(test)]
        self.dispatch_fence_pg_loads.fetch_add(1, Ordering::Relaxed);
        match timeout(
            ACCOUNT_DISPATCH_FENCE_TIMEOUT,
            self.postgres
                .account_dispatch_revision_matches(pool_id, revision),
        )
        .await
        {
            Ok(Ok(true)) => {
                permit.success();
                PoolDispatchFenceResult::Current
            }
            Ok(Ok(false)) => {
                permit.success();
                PoolDispatchFenceResult::Changed
            }
            Ok(Err(_)) => {
                permit.failure(AccountSelectionFailureKind::PostgresError);
                PoolDispatchFenceResult::CoordinatorUnavailable(AccountSelectionUnavailable {
                    kind: AccountSelectionFailureKind::PostgresError,
                    retry_after: ACCOUNT_SELECTION_RETRY_AFTER,
                })
            }
            Err(_) => {
                permit.failure(AccountSelectionFailureKind::PostgresTimeout);
                PoolDispatchFenceResult::CoordinatorUnavailable(AccountSelectionUnavailable {
                    kind: AccountSelectionFailureKind::PostgresTimeout,
                    retry_after: ACCOUNT_SELECTION_RETRY_AFTER,
                })
            }
        }
    }

    #[cfg(test)]
    pub(super) fn dispatch_fence_pg_loads_for_test(&self) -> u64 {
        self.dispatch_fence_pg_loads.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) async fn acquire_pool(
        &self,
        pool: &Account,
        config: &AccountsConfig,
    ) -> PoolAcquireResult {
        self.acquire_pool_with_model_cooldowns(pool, config, &[])
            .await
    }

    pub(super) async fn acquire_pool_with_model_cooldowns(
        &self,
        pool: &Account,
        config: &AccountsConfig,
        model_cooldown_candidates: &[String],
    ) -> PoolAcquireResult {
        self.acquire_pool_with_model_cooldowns_and_max_age(
            pool,
            config,
            model_cooldown_candidates,
            Duration::from_secs(ACCOUNT_LEASE_MAX_AGE_SECS),
        )
        .await
    }

    pub(super) async fn acquire_pool_with_model_cooldowns_and_max_age(
        &self,
        pool: &Account,
        config: &AccountsConfig,
        model_cooldown_candidates: &[String],
        max_age: Duration,
    ) -> PoolAcquireResult {
        self.acquire_pool_with_model_cooldowns_and_max_age_inner(
            pool,
            config,
            model_cooldown_candidates,
            max_age,
            0,
        )
        .await
    }

    pub(super) async fn acquire_pool_with_model_cooldowns_and_max_age_inner(
        &self,
        pool: &Account,
        config: &AccountsConfig,
        model_cooldown_candidates: &[String],
        max_age: Duration,
        epoch_reconciliations: usize,
    ) -> PoolAcquireResult {
        let Some(release_permit) = self.release_dispatcher.try_reserve() else {
            return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                wait_for: Some(Duration::from_millis(50)),
                exclude_pool_for_reselect: false,
                detail: "release_backlog_saturated",
            });
        };
        let coordination_epoch = match self.account_coordination_epoch().await {
            Ok(epoch) => epoch,
            Err(err) => {
                self.mark_account_coordinator_probe_required();
                tracing::warn!(pool_id = pool.id, error = %err, "账号 Redis 协调 epoch 暂不可用");
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "coordinator_epoch_unavailable",
                });
            }
        };
        let mut cooldown_keys = vec![format!("account:{}:cooldown", pool.id)];
        if config.model_unavailable_cooldown_mode == ModelUnavailableCooldownMode::Model {
            cooldown_keys.extend(
                model_cooldown_candidates
                    .iter()
                    .map(|model| account_model_cooldown_key(pool.id, model)),
            );
        }
        let coordinator_permit = match self.coordinator_breaker.try_begin() {
            Ok(permit) => permit,
            Err(open) if open.kind == AccountCoordinatorOpenKind::AdmissionSaturated => {
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::Full,
                    wait_for: Some(open.retry_after),
                    exclude_pool_for_reselect: false,
                    detail: "coordinator_admission_saturated",
                });
            }
            Err(open) => {
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: Some(open.retry_after),
                    exclude_pool_for_reselect: false,
                    detail: "coordinator_breaker_open",
                });
            }
        };
        let (local_account_permit, local_global_permit) =
            match self.try_acquire_local_capacity_permits(pool, config) {
                Ok(permits) => permits,
                Err(unavailable) => {
                    drop(coordinator_permit);
                    return PoolAcquireResult::Unavailable(unavailable);
                }
            };
        let lease_id = uuid::Uuid::new_v4().to_string();
        let mut pending_lease = Some(AccountLease::pending(
            self.clone(),
            pool.platform,
            pool.id,
            lease_id.clone(),
            coordination_epoch.clone(),
            max_age,
            release_permit,
            local_account_permit,
            local_global_permit,
        ));
        let acquire_result = match timeout(
            ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT,
            self.redis.acquire_account_lease(
                pool.platform,
                pool.id,
                &lease_id,
                &coordination_epoch,
                pool.max_concurrent_requests.max(1),
                config.effective_global_max_concurrent_requests(pool.platform),
                Some(max_age),
                &cooldown_keys,
            ),
        )
        .await
        {
            Ok(Ok(result)) => {
                coordinator_permit.success();
                result
            }
            Ok(Err(err)) => {
                self.mark_account_coordinator_probe_required();
                coordinator_permit.failure(AccountCoordinatorFailureKind::RedisError);
                tracing::debug!(
                    pool_id = pool.id,
                    error = %err,
                    "占用账号 Redis 并发槽失败"
                );
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_acquire_error",
                });
            }
            Err(_) => {
                self.mark_account_coordinator_probe_required();
                coordinator_permit.failure(AccountCoordinatorFailureKind::Timeout);
                return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_acquire_timeout",
                });
            }
        };
        match acquire_result {
            RedisAccountLeaseAcquireResult::Acquired {
                lease_id: acquired_lease_id,
                ..
            } if acquired_lease_id == lease_id => {
                let mut lease = pending_lease.take().expect("pending account lease");
                lease.confirm();
                PoolAcquireResult::Acquired(lease)
            }
            RedisAccountLeaseAcquireResult::Acquired { .. } => {
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_acquire_id_mismatch",
                })
            }
            RedisAccountLeaseAcquireResult::PoolCooldown { remaining } => {
                pending_lease
                    .take()
                    .expect("pending account lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::Cooldown,
                    wait_for: Some(remaining.unwrap_or_else(|| Duration::from_secs(1))),
                    exclude_pool_for_reselect: true,
                    detail: "cooldown_during_atomic_acquire",
                })
            }
            RedisAccountLeaseAcquireResult::ModelCooldown { remaining } => {
                pending_lease
                    .take()
                    .expect("pending account lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::ModelUnavailable,
                    wait_for: Some(remaining.unwrap_or_else(|| Duration::from_secs(1))),
                    exclude_pool_for_reselect: true,
                    detail: "model_cooldown_during_atomic_acquire",
                })
            }
            RedisAccountLeaseAcquireResult::PoolCapacityFull { .. } => {
                pending_lease
                    .take()
                    .expect("pending account lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::Full,
                    wait_for: None,
                    exclude_pool_for_reselect: true,
                    detail: "pool_concurrency_full_during_atomic_acquire",
                })
            }
            RedisAccountLeaseAcquireResult::GlobalCapacityFull { .. } => {
                pending_lease
                    .take()
                    .expect("pending account lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::Full,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "global_concurrency_full_during_atomic_acquire",
                })
            }
            RedisAccountLeaseAcquireResult::Released => {
                pending_lease
                    .take()
                    .expect("pending account lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: None,
                    exclude_pool_for_reselect: false,
                    detail: "lease_released_before_acquire",
                })
            }
            RedisAccountLeaseAcquireResult::CoordinatorEpochMismatch { .. } => {
                pending_lease
                    .take()
                    .expect("pending account lease")
                    .disarm();
                if epoch_reconciliations >= 3 {
                    return PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                        reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                        wait_for: None,
                        exclude_pool_for_reselect: false,
                        detail: "coordinator_epoch_churn",
                    });
                }
                self.mark_account_coordinator_probe_required();
                Box::pin(self.acquire_pool_with_model_cooldowns_and_max_age_inner(
                    pool,
                    config,
                    model_cooldown_candidates,
                    max_age,
                    epoch_reconciliations + 1,
                ))
                .await
            }
            RedisAccountLeaseAcquireResult::CoordinatorRecovering { remaining, .. } => {
                pending_lease
                    .take()
                    .expect("pending account lease")
                    .disarm();
                PoolAcquireResult::Unavailable(PoolAcquireUnavailable {
                    reason: PoolCapacityWaitReason::CoordinatorUnavailable,
                    wait_for: Some(remaining),
                    exclude_pool_for_reselect: false,
                    detail: "coordinator_restart_recovery",
                })
            }
        }
    }

    pub(super) async fn touch_pool(
        &self,
        platform: Platform,
        pool_id: u64,
        lease_id: &str,
        ttl_secs: usize,
        coordination_epoch: &str,
    ) -> anyhow::Result<bool> {
        let current_epoch = self.account_coordination_epoch().await?;
        if current_epoch != coordination_epoch {
            return Ok(false);
        }
        match self
            .redis
            .touch_account_lease(platform, pool_id, lease_id, ttl_secs, coordination_epoch)
            .await
        {
            Ok(touched) => return Ok(touched),
            Err(err) => {
                self.mark_account_coordinator_probe_required();
                return Err(err);
            }
        }
    }
}
