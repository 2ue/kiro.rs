//! 调度职责：capacity。

use super::*;
use crate::common::contracts::platform::Platform;

const ACCOUNT_QUEUE_LEASE_SAFETY_MARGIN_SECS: u64 = 60;

const ACCOUNT_QUEUE_LEASE_RENEW_INTERVAL_MAX_SECS: u64 = 20;

pub(super) const ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) const ACCOUNT_QUEUE_REDIS_RETRY_DELAY: Duration = Duration::from_millis(50);

pub(super) struct AccountQueueGuard {
    pub(super) platform: Platform,
    pub(super) manager: DispatchManager,
    pub(super) lease_id: String,
    pub(super) lease_ttl_secs: u64,
    next_renew_at: Option<Instant>,
    pub(super) released: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct QueueLeasePolicy {
    pub(super) ttl_secs: u64,
    pub(super) renewal_required: bool,
}

pub(super) fn account_queue_lease_policy(max_wait: Option<Duration>) -> QueueLeasePolicy {
    let Some(max_wait) = max_wait else {
        return QueueLeasePolicy {
            ttl_secs: ACCOUNT_QUEUE_LEASE_SAFETY_MARGIN_SECS,
            renewal_required: true,
        };
    };
    let rounded_wait_secs = max_wait
        .as_secs()
        .saturating_add(u64::from(max_wait.subsec_nanos() > 0));
    QueueLeasePolicy {
        ttl_secs: rounded_wait_secs
            .saturating_add(ACCOUNT_QUEUE_LEASE_SAFETY_MARGIN_SECS)
            .max(ACCOUNT_QUEUE_LEASE_SAFETY_MARGIN_SECS),
        renewal_required: false,
    }
}

impl AccountQueueGuard {
    pub(super) fn new(
        manager: DispatchManager,
        platform: Platform,
        lease_id: String,
        policy: QueueLeasePolicy,
    ) -> Self {
        Self {
            manager,
            platform,
            lease_id,
            lease_ttl_secs: policy.ttl_secs,
            next_renew_at: policy.renewal_required.then(|| {
                let renew_interval_secs =
                    (policy.ttl_secs / 3).clamp(1, ACCOUNT_QUEUE_LEASE_RENEW_INTERVAL_MAX_SECS);
                Instant::now() + Duration::from_secs(renew_interval_secs)
            }),
            released: false,
        }
    }

    pub(super) fn disarm(mut self) {
        self.released = true;
    }

    async fn renew_if_needed(&mut self) -> anyhow::Result<()> {
        if self
            .next_renew_at
            .is_none_or(|renew_at| Instant::now() < renew_at)
        {
            return Ok(());
        }
        let renewed = timeout(
            ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT,
            self.manager.redis.renew_account_dispatch_queue(
                self.platform,
                &self.lease_id,
                self.lease_ttl_secs,
            ),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "Redis account queue renewal timed out after {}ms",
                ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT.as_millis()
            )
        })??;
        if !renewed {
            anyhow::bail!("Redis account queue lease expired before renewal");
        }
        let renew_interval_secs =
            (self.lease_ttl_secs / 3).clamp(1, ACCOUNT_QUEUE_LEASE_RENEW_INTERVAL_MAX_SECS);
        self.next_renew_at = Some(Instant::now() + Duration::from_secs(renew_interval_secs));
        Ok(())
    }

    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        release_account_queue_lease_reliably(
            self.manager.clone(),
            self.platform,
            self.lease_id.clone(),
        );
    }
}

impl Drop for AccountQueueGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PoolCapacityWaitReason {
    Full,
    Cooldown,
    ModelUnavailable,
    CoordinatorUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PoolCoordinatorUnavailableKind {
    AdmissionSaturated,
    PostgresCircuitOpen,
    PostgresError,
    PostgresTimeout,
    RedisError,
}

impl PoolCoordinatorUnavailableKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::AdmissionSaturated => "admission_saturated",
            Self::PostgresCircuitOpen => "postgres_circuit_open",
            Self::PostgresError => "postgres_error",
            Self::PostgresTimeout => "postgres_timeout",
            Self::RedisError => "redis_error",
        }
    }
}

impl PoolCapacityWaitReason {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Cooldown => "cooldown",
            Self::ModelUnavailable => "model_unavailable",
            Self::CoordinatorUnavailable => "coordinator_unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PoolCooldownScope {
    Pool,
    Model,
}

impl PoolCooldownScope {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Pool => "pool",
            Self::Model => "model",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct PoolAcquireUnavailable {
    pub(super) reason: PoolCapacityWaitReason,
    pub(super) wait_for: Option<Duration>,
    pub(super) exclude_pool_for_reselect: bool,
    pub(super) detail: &'static str,
}

#[derive(Debug, Clone)]
pub(super) struct PoolCapacityWaitContext {
    pub(super) reason: PoolCapacityWaitReason,
    pub(super) wait_for: Option<Duration>,
    pub(super) cooldown_reason: Option<String>,
    pub(super) cooldown_scope: Option<PoolCooldownScope>,
    pub(super) cooldown_remaining_secs: Option<u64>,
    pub(super) eligible_pools: usize,
    pub(super) available_pools: usize,
    pub(super) temporary_unavailable_pools: usize,
    pub(super) coordinator_unavailable_kind: Option<PoolCoordinatorUnavailableKind>,
}

impl PoolCapacityWaitContext {
    pub(super) fn from_unavailable(unavailable: &PoolAcquireUnavailable) -> Self {
        Self {
            reason: unavailable.reason,
            wait_for: unavailable.wait_for,
            cooldown_reason: None,
            cooldown_scope: None,
            cooldown_remaining_secs: unavailable.wait_for.map(|duration| duration.as_secs()),
            eligible_pools: 0,
            available_pools: 0,
            temporary_unavailable_pools: 0,
            coordinator_unavailable_kind: None,
        }
    }

    fn is_model_unavailable(&self) -> bool {
        self.reason == PoolCapacityWaitReason::ModelUnavailable
            || self.cooldown_reason.as_deref() == Some("model_unavailable")
    }
}

pub(super) enum ExternalCapacityDecision {
    Retry,
    FinalError(AccountFinalError),
}

#[derive(Clone, Copy)]
struct CapacityWaitDeadline {
    deadline: Instant,
    dispatch_limited: bool,
    configured_wait: Duration,
}

impl CapacityWaitDeadline {
    fn new(
        started: Instant,
        configured_wait: Duration,
        dispatch_deadline: Option<Instant>,
    ) -> Self {
        let queue_deadline = started + configured_wait;
        let dispatch_limited = dispatch_deadline.is_some_and(|deadline| deadline <= queue_deadline);
        Self {
            deadline: dispatch_deadline
                .filter(|_| dispatch_limited)
                .unwrap_or(queue_deadline),
            dispatch_limited,
            configured_wait,
        }
    }

    fn remaining(self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }

    fn expiration(self, now: Instant) -> Option<(&'static str, String)> {
        if now < self.deadline {
            return None;
        }
        Some(if self.dispatch_limited {
            (
                "account_deadline_exceeded",
                "Request dispatch deadline exceeded".to_string(),
            )
        } else {
            (
                "account_wait_timeout",
                format!(
                    "Request capacity wait timed out after {} seconds",
                    self.configured_wait.as_secs()
                ),
            )
        })
    }
}

impl DispatchManager {
    pub(super) async fn handle_capacity_unavailable(
        &self,
        route: &DispatchRequest,
        attempts: Vec<AccountAttempt>,
        config: &AccountsConfig,
        context: PoolCapacityWaitContext,
        queue_guard: &mut Option<AccountQueueGuard>,
        wait_started_at: &mut Option<Instant>,
        capacity_waiter: &mut CapacityWaiter,
        dispatch_deadline: Option<Instant>,
    ) -> ExternalCapacityDecision {
        let reason = context.reason;
        let wait_for = context.wait_for;
        if reason == PoolCapacityWaitReason::CoordinatorUnavailable {
            if config.capacity_mode != CapacityMode::Wait {
                let (error_type, message) = external_capacity_error(reason);
                self.record_external_failure(
                    route,
                    None,
                    attempts,
                    error_type,
                    message,
                    synthetic_external_capacity_error_diagnostics(
                        route,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "external_dispatch",
                        config,
                        Some(&context),
                    ),
                );
                return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    error_type,
                    message,
                    &route.ctx.error_id,
                ));
            }

            let started = *wait_started_at.get_or_insert_with(Instant::now);
            let configured_wait = Duration::from_secs(config.effective_dispatch_max_wait_secs());
            let wait_deadline =
                CapacityWaitDeadline::new(started, configured_wait, dispatch_deadline);
            if wait_deadline.remaining(Instant::now()).is_zero() {
                let (error_type, message) = external_capacity_error(reason);
                self.record_external_failure(
                    route,
                    None,
                    attempts,
                    error_type,
                    message,
                    synthetic_external_capacity_error_diagnostics(
                        route,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "external_dispatch",
                        config,
                        Some(&context),
                    ),
                );
                return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    error_type,
                    message,
                    &route.ctx.error_id,
                ));
            }

            // Redis itself is the account capacity coordinator, so do not
            // try to enter the Redis-backed queue while the coordinator is
            // unavailable. Sleep briefly within the dispatch deadline, then let
            // the caller re-read the coordinator and select a pool if it has
            // recovered.
            let mut wakeup = wait_for
                .unwrap_or_else(|| Duration::from_millis(100))
                .min(Duration::from_secs(1));
            let remaining = wait_deadline.remaining(Instant::now());
            if remaining.is_zero() {
                let (error_type, message) = external_capacity_error(reason);
                self.record_external_failure(
                    route,
                    None,
                    attempts,
                    error_type,
                    message,
                    synthetic_external_capacity_error_diagnostics(
                        route,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "external_dispatch",
                        config,
                        Some(&context),
                    ),
                );
                return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    error_type,
                    message,
                    &route.ctx.error_id,
                ));
            }
            wakeup = wakeup.min(remaining);
            if !wakeup.is_zero() {
                let _ = timeout(wakeup, capacity_waiter.wait_for_change()).await;
            }
            return ExternalCapacityDecision::Retry;
        }

        if context.is_model_unavailable() || config.capacity_mode != CapacityMode::Wait {
            let (error_type, message) = external_capacity_error(reason);
            self.record_external_failure(
                route,
                None,
                attempts,
                error_type,
                message,
                synthetic_external_capacity_error_diagnostics(
                    route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                    config,
                    Some(&context),
                ),
            );
            return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                error_type,
                message,
                &route.ctx.error_id,
            ));
        }

        let started = *wait_started_at.get_or_insert_with(Instant::now);
        let configured_wait = Duration::from_secs(config.effective_dispatch_max_wait_secs());
        let wait_deadline = CapacityWaitDeadline::new(started, configured_wait, dispatch_deadline);
        let now = Instant::now();
        let remaining = wait_deadline.remaining(now);
        if let Some((error_type, message)) = wait_deadline.expiration(now) {
            self.record_external_failure(
                route,
                None,
                attempts,
                error_type,
                &message,
                synthetic_external_capacity_error_diagnostics(
                    route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                    config,
                    Some(&context),
                ),
            );
            return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                error_type,
                message,
                &route.ctx.error_id,
            ));
        }

        if queue_guard.is_none() {
            match self
                .enter_account_queue(
                    route.ctx.facts.platform,
                    config.effective_max_queued_requests(route.ctx.facts.platform),
                    remaining,
                )
                .await
            {
                Ok(Some(guard)) => *queue_guard = Some(guard),
                Ok(None) => {
                    let message = "Request dispatch queue is full";
                    self.record_external_failure(
                        route,
                        None,
                        attempts,
                        "account_queue_full",
                        message,
                        synthetic_external_capacity_error_diagnostics(
                            route,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "external_dispatch",
                            config,
                            Some(&context),
                        ),
                    );
                    return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "account_queue_full",
                        message,
                        &route.ctx.error_id,
                    ));
                }
                Err(err) => {
                    tracing::warn!(error = %err, "占用账号 Redis 调度排队 lease 失败");
                    let message =
                        "Request dispatch queue unavailable: Redis coordination unavailable";
                    self.record_external_failure(
                        route,
                        None,
                        attempts,
                        "account_queue_error",
                        message,
                        synthetic_external_capacity_error_diagnostics(
                            route,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "external_dispatch",
                            config,
                            Some(&context),
                        ),
                    );
                    return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "account_queue_error",
                        message,
                        &route.ctx.error_id,
                    ));
                }
            }
        }
        let queue_renew_error = match queue_guard.as_mut() {
            Some(guard) => guard.renew_if_needed().await.err(),
            None => None,
        };
        if let Some(err) = queue_renew_error {
            tracing::warn!(error = %err, "续期账号 Redis 调度排队 lease 失败");
            let message = "Request dispatch queue unavailable: Redis coordination unavailable";
            self.record_external_failure(
                route,
                None,
                attempts,
                "account_queue_error",
                message,
                synthetic_external_capacity_error_diagnostics(
                    route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                    config,
                    Some(&context),
                ),
            );
            return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "account_queue_error",
                message,
                &route.ctx.error_id,
            ));
        }

        let mut wakeup = wait_for
            .unwrap_or_else(|| Duration::from_secs(1))
            .min(Duration::from_secs(1));
        let now = Instant::now();
        let remaining = wait_deadline.remaining(now);
        if let Some((error_type, message)) = wait_deadline.expiration(now) {
            self.record_external_failure(
                route,
                None,
                attempts,
                error_type,
                &message,
                synthetic_external_capacity_error_diagnostics(
                    route,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "external_dispatch",
                    config,
                    Some(&context),
                ),
            );
            return ExternalCapacityDecision::FinalError(external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                error_type,
                message,
                &route.ctx.error_id,
            ));
        }
        wakeup = wakeup.min(remaining);
        if !wakeup.is_zero() {
            let _ = timeout(wakeup, capacity_waiter.wait_for_change()).await;
        }
        ExternalCapacityDecision::Retry
    }

    pub(super) async fn enter_account_queue(
        &self,
        platform: Platform,
        max_queued: u32,
        max_wait: Duration,
    ) -> anyhow::Result<Option<AccountQueueGuard>> {
        let lease_id = uuid::Uuid::new_v4().to_string();
        let lease_policy = account_queue_lease_policy(Some(max_wait));
        // Arm cleanup before awaiting Redis so cancellation and commit-unknown both remove this ID.
        let guard = AccountQueueGuard::new(self.clone(), platform, lease_id.clone(), lease_policy);
        let admitted = timeout(
            ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT,
            self.redis.try_enter_account_dispatch_queue(
                platform,
                &lease_id,
                max_queued,
                lease_policy.ttl_secs,
            ),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "Redis account queue admission timed out after {}ms",
                ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT.as_millis()
            )
        })??;
        if admitted {
            Ok(Some(guard))
        } else {
            guard.disarm();
            Ok(None)
        }
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[test]
    fn repeated_early_wakeups_preserve_the_shared_deadline() {
        let started = Instant::now();
        let shared_deadline = started + Duration::from_millis(50);
        for elapsed_ms in [0, 10, 25, 40, 49] {
            let deadline =
                CapacityWaitDeadline::new(started, Duration::from_secs(60), Some(shared_deadline));
            let now = started + Duration::from_millis(elapsed_ms);
            assert!(
                deadline.expiration(now).is_none(),
                "wakeup at {elapsed_ms}ms"
            );
            assert_eq!(
                deadline.remaining(now),
                Duration::from_millis(50 - elapsed_ms),
                "wakeup must not deduct previously waited time twice"
            );
        }
        let deadline =
            CapacityWaitDeadline::new(started, Duration::from_secs(60), Some(shared_deadline));
        let (code, _) = deadline.expiration(shared_deadline).unwrap();
        assert_eq!(code, "account_deadline_exceeded");
        assert!(deadline.remaining(shared_deadline).is_zero());
        assert!(
            !external_capacity_final_error(
                StatusCode::SERVICE_UNAVAILABLE,
                code,
                "expired",
                "test"
            )
            .retryable
        );
    }

    #[test]
    fn capacity_timeout_classification_follows_the_first_deadline() {
        let started = Instant::now();
        let configured_wait = Duration::from_secs(2);
        let queue_deadline = started + configured_wait;
        for shared_deadline in [None, Some(queue_deadline + Duration::from_secs(1))] {
            let deadline = CapacityWaitDeadline::new(started, configured_wait, shared_deadline);
            assert!(
                deadline
                    .expiration(queue_deadline - Duration::from_millis(1))
                    .is_none()
            );
            let (code, message) = deadline.expiration(queue_deadline).unwrap();
            assert_eq!(code, "account_wait_timeout");
            assert_eq!(message, "Request capacity wait timed out after 2 seconds");
            assert!(
                external_capacity_final_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    code,
                    message,
                    "test"
                )
                .retryable
            );
        }
        for shared_deadline in [queue_deadline - Duration::from_secs(1), queue_deadline] {
            let deadline =
                CapacityWaitDeadline::new(started, configured_wait, Some(shared_deadline));
            assert_eq!(
                deadline.expiration(shared_deadline).unwrap().0,
                "account_deadline_exceeded"
            );
        }
    }
}
