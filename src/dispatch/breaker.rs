//! 调度职责：breaker。

use super::*;

pub(super) const ACCOUNT_COORDINATOR_MAX_IN_FLIGHT: usize = 256;

const ACCOUNT_COORDINATOR_BREAKER_BACKOFF_SECS: [u64; 6] = [1, 2, 4, 8, 16, 30];

pub(super) const ACCOUNT_SELECTION_MAX_IN_FLIGHT: usize = 32;

const ACCOUNT_SELECTION_BREAKER_BACKOFF_MILLIS: [u64; 4] = [100, 250, 500, 1_000];

const ACCOUNT_SELECTION_BREAKER_JITTER_PERCENT: u8 = 20;

pub(super) const ACCOUNT_SELECTION_RETRY_AFTER: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccountSelectionFailureKind {
    AdmissionSaturated,
    BreakerOpen,
    PostgresError,
    PostgresTimeout,
}

impl AccountSelectionFailureKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::AdmissionSaturated => "admission_saturated",
            Self::BreakerOpen => "breaker_open",
            Self::PostgresError => "postgres_error",
            Self::PostgresTimeout => "postgres_timeout",
        }
    }

    pub(super) fn coordinator_kind(self) -> PoolCoordinatorUnavailableKind {
        match self {
            Self::AdmissionSaturated => PoolCoordinatorUnavailableKind::AdmissionSaturated,
            Self::BreakerOpen => PoolCoordinatorUnavailableKind::PostgresCircuitOpen,
            Self::PostgresError => PoolCoordinatorUnavailableKind::PostgresError,
            Self::PostgresTimeout => PoolCoordinatorUnavailableKind::PostgresTimeout,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AccountSelectionUnavailable {
    pub(super) kind: AccountSelectionFailureKind,
    pub(super) retry_after: Duration,
}

#[derive(Debug, Default)]
pub(super) struct AccountSelectionBreakerState {
    pub(super) generation: u64,
    pub(super) consecutive_failures: usize,
    pub(super) open_until: Option<Instant>,
    pub(super) recovery_probe_in_flight: bool,
}

#[derive(Debug, Default)]
pub(super) struct AccountSelectionBreakerStats {
    pub(super) postgres_attempts: AtomicU64,
    pub(super) saturated: AtomicU64,
    pub(super) fail_fast: AtomicU64,
    pub(super) recovery_probes: AtomicU64,
    pub(super) failures: AtomicU64,
    transitions: AtomicU64,
    pub(super) recoveries: AtomicU64,
    pub(super) cancelled_probes: AtomicU64,
    suppressed: AtomicU64,
}

#[derive(Debug)]
pub(super) struct AccountSelectionBreaker {
    pub(super) state: SyncMutex<AccountSelectionBreakerState>,
    pub(super) stats: AccountSelectionBreakerStats,
    pub(super) operation_semaphore: Arc<Semaphore>,
    backoffs: Vec<Duration>,
    jitter_percent: u8,
    min_failure_backoff: Duration,
}

impl Default for AccountSelectionBreaker {
    fn default() -> Self {
        Self::new_with_min_backoff(
            ACCOUNT_SELECTION_MAX_IN_FLIGHT,
            ACCOUNT_SELECTION_BREAKER_BACKOFF_MILLIS
                .into_iter()
                .map(Duration::from_millis)
                .collect(),
            ACCOUNT_SELECTION_BREAKER_JITTER_PERCENT,
            ACCOUNT_SELECTION_RETRY_AFTER,
        )
    }
}

impl AccountSelectionBreaker {
    #[cfg(test)]
    pub(super) fn new(max_in_flight: usize, backoffs: Vec<Duration>, jitter_percent: u8) -> Self {
        Self::new_with_min_backoff(max_in_flight, backoffs, jitter_percent, Duration::ZERO)
    }

    fn new_with_min_backoff(
        max_in_flight: usize,
        backoffs: Vec<Duration>,
        jitter_percent: u8,
        min_failure_backoff: Duration,
    ) -> Self {
        let backoffs = if backoffs.is_empty() {
            vec![Duration::from_millis(100)]
        } else {
            backoffs
                .into_iter()
                .map(|backoff| backoff.max(Duration::from_millis(1)))
                .collect()
        };
        Self {
            state: SyncMutex::new(AccountSelectionBreakerState::default()),
            stats: AccountSelectionBreakerStats::default(),
            operation_semaphore: Arc::new(Semaphore::new(max_in_flight.max(1))),
            backoffs,
            jitter_percent: jitter_percent.min(50),
            min_failure_backoff,
        }
    }

    fn base_backoff_for_failure(&self, consecutive_failures: usize) -> Duration {
        self.backoffs[consecutive_failures
            .saturating_sub(1)
            .min(self.backoffs.len().saturating_sub(1))]
    }

    pub(super) fn backoff_for_failure(
        &self,
        consecutive_failures: usize,
        generation: u64,
    ) -> Duration {
        deterministic_duration_jitter(
            self.base_backoff_for_failure(consecutive_failures),
            self.jitter_percent,
            generation ^ (consecutive_failures as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        )
        .max(self.min_failure_backoff)
    }

    pub(super) fn try_begin(
        self: &Arc<Self>,
    ) -> Result<AccountSelectionPermit, AccountSelectionUnavailable> {
        let operation_permit = match self.operation_semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.stats.saturated.fetch_add(1, Ordering::Relaxed);
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(AccountSelectionUnavailable {
                    kind: AccountSelectionFailureKind::AdmissionSaturated,
                    retry_after: Duration::from_millis(100),
                });
            }
        };
        let now = Instant::now();
        let mut state = self.state.lock();
        let recovery_probe = match state.open_until {
            Some(open_until) if open_until > now => {
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(AccountSelectionUnavailable {
                    kind: AccountSelectionFailureKind::BreakerOpen,
                    retry_after: open_until.saturating_duration_since(now),
                });
            }
            Some(_) => {
                if state.recovery_probe_in_flight {
                    self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                    self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                    return Err(AccountSelectionUnavailable {
                        kind: AccountSelectionFailureKind::BreakerOpen,
                        retry_after: ACCOUNT_SELECTION_RETRY_AFTER,
                    });
                }
                state.recovery_probe_in_flight = true;
                self.stats.recovery_probes.fetch_add(1, Ordering::Relaxed);
                true
            }
            None => false,
        };
        self.stats.postgres_attempts.fetch_add(1, Ordering::Relaxed);
        Ok(AccountSelectionPermit {
            breaker: self.clone(),
            generation: state.generation,
            recovery_probe,
            completed: false,
            _operation_permit: operation_permit,
        })
    }

    fn complete_success(&self, generation: u64, recovery_probe: bool) {
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        if recovery_probe {
            state.generation = state.generation.wrapping_add(1);
            state.consecutive_failures = 0;
            state.open_until = None;
            state.recovery_probe_in_flight = false;
            self.stats.recoveries.fetch_add(1, Ordering::Relaxed);
            let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
            tracing::info!(
                suppressed_requests = suppressed,
                "账号 PostgreSQL selection 恢复，关闭准入熔断"
            );
        }
    }

    fn complete_failure(
        &self,
        generation: u64,
        recovery_probe: bool,
        kind: AccountSelectionFailureKind,
    ) {
        self.stats.failures.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        state.recovery_probe_in_flight = false;
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        let backoff = self.backoff_for_failure(state.consecutive_failures, state.generation);
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.transitions.fetch_add(1, Ordering::Relaxed);
        let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
        tracing::warn!(
            failure_kind = kind.as_str(),
            recovery_probe,
            consecutive_failures = state.consecutive_failures,
            backoff_ms = backoff.as_millis(),
            suppressed_requests = suppressed,
            "账号 PostgreSQL selection 不可用，短期暂停新的查询"
        );
    }

    fn cancel_probe(&self, generation: u64) {
        let mut state = self.state.lock();
        if generation != state.generation || !state.recovery_probe_in_flight {
            return;
        }
        state.recovery_probe_in_flight = false;
        let failure_count = state.consecutive_failures.max(1);
        let backoff = self.backoff_for_failure(failure_count, state.generation);
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.cancelled_probes.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) struct AccountSelectionPermit {
    pub(super) breaker: Arc<AccountSelectionBreaker>,
    pub(super) generation: u64,
    pub(super) recovery_probe: bool,
    pub(super) completed: bool,
    _operation_permit: OwnedSemaphorePermit,
}

impl AccountSelectionPermit {
    pub(super) fn success(mut self) {
        self.completed = true;
        self.breaker
            .complete_success(self.generation, self.recovery_probe);
    }

    pub(super) fn failure(mut self, kind: AccountSelectionFailureKind) {
        self.completed = true;
        self.breaker
            .complete_failure(self.generation, self.recovery_probe, kind);
    }
}

impl Drop for AccountSelectionPermit {
    fn drop(&mut self) {
        if !self.completed && self.recovery_probe {
            self.breaker.cancel_probe(self.generation);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccountCoordinatorFailureKind {
    RedisError,
    Timeout,
}

impl AccountCoordinatorFailureKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::RedisError => "redis_error",
            Self::Timeout => "timeout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccountCoordinatorOpenKind {
    BreakerOpen,
    AdmissionSaturated,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AccountCoordinatorOpen {
    pub(super) kind: AccountCoordinatorOpenKind,
    pub(super) retry_after: Duration,
}

impl std::fmt::Display for AccountCoordinatorOpen {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self.kind {
            AccountCoordinatorOpenKind::BreakerOpen => "breaker is open",
            AccountCoordinatorOpenKind::AdmissionSaturated => "admission saturated",
        };
        write!(
            formatter,
            "account coordinator {reason}; retry after {}ms",
            self.retry_after.as_millis().max(1)
        )
    }
}

impl std::error::Error for AccountCoordinatorOpen {}

#[derive(Debug)]
pub(super) struct AccountCoordinatorBreakerState {
    pub(super) generation: u64,
    pub(super) consecutive_failures: usize,
    pub(super) open_until: Option<Instant>,
    pub(super) recovery_probe_in_flight: bool,
}

impl Default for AccountCoordinatorBreakerState {
    fn default() -> Self {
        Self {
            generation: 0,
            consecutive_failures: 0,
            open_until: None,
            recovery_probe_in_flight: false,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct AccountCoordinatorBreakerStats {
    pub(super) admitted: AtomicU64,
    pub(super) saturated: AtomicU64,
    pub(super) fail_fast: AtomicU64,
    pub(super) recovery_probes: AtomicU64,
    pub(super) failures: AtomicU64,
    pub(super) recoveries: AtomicU64,
    pub(super) cancelled_probes: AtomicU64,
    suppressed: AtomicU64,
}

#[derive(Debug)]
pub(super) struct AccountCoordinatorBreaker {
    pub(super) state: SyncMutex<AccountCoordinatorBreakerState>,
    pub(super) stats: AccountCoordinatorBreakerStats,
    pub(super) backoffs: Vec<Duration>,
    pub(super) operation_semaphore: Arc<Semaphore>,
}

impl Default for AccountCoordinatorBreaker {
    fn default() -> Self {
        Self::new(
            ACCOUNT_COORDINATOR_BREAKER_BACKOFF_SECS
                .into_iter()
                .map(Duration::from_secs)
                .collect(),
        )
    }
}

impl AccountCoordinatorBreaker {
    pub(super) fn new(backoffs: Vec<Duration>) -> Self {
        let backoffs = if backoffs.is_empty() {
            vec![Duration::from_secs(1)]
        } else {
            backoffs
                .into_iter()
                .map(|backoff| backoff.max(Duration::from_millis(1)))
                .collect()
        };
        Self {
            state: SyncMutex::new(AccountCoordinatorBreakerState::default()),
            stats: AccountCoordinatorBreakerStats::default(),
            backoffs,
            operation_semaphore: Arc::new(Semaphore::new(ACCOUNT_COORDINATOR_MAX_IN_FLIGHT)),
        }
    }

    pub(super) fn backoff_for_failure(&self, consecutive_failures: usize) -> Duration {
        self.backoffs[consecutive_failures
            .saturating_sub(1)
            .min(self.backoffs.len().saturating_sub(1))]
    }

    pub(super) fn try_begin(
        self: &Arc<Self>,
    ) -> Result<AccountCoordinatorPermit, AccountCoordinatorOpen> {
        let operation_permit = match self.operation_semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.stats.saturated.fetch_add(1, Ordering::Relaxed);
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(AccountCoordinatorOpen {
                    kind: AccountCoordinatorOpenKind::AdmissionSaturated,
                    retry_after: Duration::from_millis(100),
                });
            }
        };
        let now = Instant::now();
        let mut state = self.state.lock();
        let recovery_probe = match state.open_until {
            Some(open_until) if open_until > now => {
                self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                return Err(AccountCoordinatorOpen {
                    kind: AccountCoordinatorOpenKind::BreakerOpen,
                    retry_after: open_until.saturating_duration_since(now),
                });
            }
            Some(_) => {
                if state.recovery_probe_in_flight {
                    self.stats.fail_fast.fetch_add(1, Ordering::Relaxed);
                    self.stats.suppressed.fetch_add(1, Ordering::Relaxed);
                    return Err(AccountCoordinatorOpen {
                        kind: AccountCoordinatorOpenKind::BreakerOpen,
                        retry_after: Duration::from_millis(100),
                    });
                }
                state.recovery_probe_in_flight = true;
                self.stats.recovery_probes.fetch_add(1, Ordering::Relaxed);
                true
            }
            None => false,
        };
        self.stats.admitted.fetch_add(1, Ordering::Relaxed);
        Ok(AccountCoordinatorPermit {
            breaker: self.clone(),
            generation: state.generation,
            recovery_probe,
            completed: false,
            _operation_permit: operation_permit,
        })
    }

    fn complete_success(&self, generation: u64, recovery_probe: bool) {
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        if recovery_probe {
            state.generation = state.generation.wrapping_add(1);
            state.consecutive_failures = 0;
            state.open_until = None;
            state.recovery_probe_in_flight = false;
            self.stats.recoveries.fetch_add(1, Ordering::Relaxed);
            let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
            tracing::info!(
                suppressed_requests = suppressed,
                "账号 Redis coordinator 恢复，关闭准入熔断"
            );
        }
    }

    fn complete_failure(
        &self,
        generation: u64,
        recovery_probe: bool,
        kind: AccountCoordinatorFailureKind,
    ) {
        let mut state = self.state.lock();
        if generation != state.generation {
            return;
        }
        state.recovery_probe_in_flight = false;
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        let backoff = self.backoff_for_failure(state.consecutive_failures);
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.failures.fetch_add(1, Ordering::Relaxed);
        let suppressed = self.stats.suppressed.swap(0, Ordering::Relaxed);
        tracing::warn!(
            failure_kind = kind.as_str(),
            recovery_probe,
            consecutive_failures = state.consecutive_failures,
            backoff_ms = backoff.as_millis(),
            suppressed_requests = suppressed,
            "账号 Redis coordinator 不可用，暂停新的账号准入"
        );
    }

    fn cancel_probe(&self, generation: u64) {
        let mut state = self.state.lock();
        if generation != state.generation || !state.recovery_probe_in_flight {
            return;
        }
        state.recovery_probe_in_flight = false;
        let backoff = self.backoff_for_failure(state.consecutive_failures.max(1));
        state.open_until = Some(Instant::now() + backoff);
        state.generation = state.generation.wrapping_add(1);
        self.stats.cancelled_probes.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) struct AccountCoordinatorPermit {
    pub(super) breaker: Arc<AccountCoordinatorBreaker>,
    pub(super) generation: u64,
    pub(super) recovery_probe: bool,
    pub(super) completed: bool,
    _operation_permit: OwnedSemaphorePermit,
}

impl AccountCoordinatorPermit {
    pub(super) fn success(mut self) {
        self.completed = true;
        self.breaker
            .complete_success(self.generation, self.recovery_probe);
    }

    pub(super) fn failure(mut self, kind: AccountCoordinatorFailureKind) {
        self.completed = true;
        self.breaker
            .complete_failure(self.generation, self.recovery_probe, kind);
    }
}

impl Drop for AccountCoordinatorPermit {
    fn drop(&mut self) {
        if !self.completed && self.recovery_probe {
            self.breaker.cancel_probe(self.generation);
        }
    }
}
