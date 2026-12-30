use std::time::Duration as StdDuration;

use crate::kiro::model::credentials::KiroCredentials;

use super::concurrency::InFlightLeaseGuard;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InFlightKind {
    Api,
    Stream,
    Mcp,
    Test,
}

impl InFlightKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            InFlightKind::Api => "api",
            InFlightKind::Stream => "stream",
            InFlightKind::Mcp => "mcp",
            InFlightKind::Test => "test",
        }
    }

    pub(super) fn from_str(value: &str) -> Self {
        match value {
            "stream" => InFlightKind::Stream,
            "mcp" => InFlightKind::Mcp,
            "test" => InFlightKind::Test,
            _ => InFlightKind::Api,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CredentialAuthUpdate {
    pub access_token: Option<String>,
    pub expires_at: Option<String>,
    pub refresh_token: Option<String>,
    pub auth_method: Option<String>,
    pub provider: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub token_endpoint: Option<String>,
    pub issuer_url: Option<String>,
    pub scopes: Option<String>,
    pub kiro_api_key: Option<String>,
    pub region: Option<String>,
    pub auth_region: Option<String>,
    pub api_region: Option<String>,
    pub machine_id: Option<String>,
    /// 凭据级客户端画像覆盖（None 表示继承全局）。
    pub kiro_version: Option<String>,
    pub system_version: Option<String>,
    pub node_version: Option<String>,
    pub email: Option<String>,
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransientFailureKind {
    RateLimit,
    Server,
    Network,
    Stream,
    Protocol,
    Auth,
}

impl TransientFailureKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::RateLimit => "rate_limit",
            Self::Server => "server",
            Self::Network => "network",
            Self::Stream => "stream",
            Self::Protocol => "protocol",
            Self::Auth => "auth",
        }
    }
}

pub const EXTERNAL_CREDENTIAL_CONTEXT_ID: u64 = 0;

/// API 调用上下文
///
/// 绑定特定凭据的调用上下文，确保 token、credentials 和 id 的一致性
/// 用于解决并发调用时 current_id 竞态问题
pub struct CallContext {
    /// 凭据 ID（用于 report_success/report_failure）
    pub id: u64,
    /// 凭据信息（用于构建请求头）
    pub credentials: KiroCredentials,
    /// 访问 Token
    pub token: String,
    /// 本次请求是否实际命中了已有会话绑定。
    pub sticky_bound: bool,
    /// 本次请求是否从已有会话绑定临时 fallback 到其他凭据。
    pub fallback_from_sticky: bool,
    /// 本次调度占用的并发 lease；Admin 手动测试等未跟踪调用为 None。
    pub(super) in_flight_lease: Option<InFlightLeaseGuard>,
}

impl CallContext {
    #[cfg(test)]
    pub(crate) fn in_flight_lease_id(&self) -> Option<u64> {
        self.in_flight_lease.as_ref().map(InFlightLeaseGuard::id)
    }

    pub fn release_in_flight(&mut self) {
        self.in_flight_lease = None;
    }

    pub fn take_in_flight_lease(&mut self) -> Option<InFlightLeaseGuard> {
        self.in_flight_lease.take()
    }

    pub fn mark_in_flight_kind(&self, kind: InFlightKind) {
        if let Some(lease) = &self.in_flight_lease {
            lease.set_kind(kind);
        }
    }
}

/// Whether a dispatch is a request's first or a retry after an attempt it was admitted for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchAdmission {
    /// A new request: it waits in the dispatch queue only while the queue has room.
    New,
    /// The request already held a slot and gave it back after an upstream failure. Turning it
    /// away now would hand the client an error the pool could still absorb, so it queues even
    /// when the queue is full. At most one such retry exists per slot just released, so the
    /// queue stays bounded by its limit plus the pool's slots.
    Retry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquireMode {
    WaitForCapacity,
    FailFastOnCapacity,
    FailFastOnCapacityWaitForRedis(StdDuration),
    WaitForCapacityRedisDegradedMax(StdDuration),
    /// Keep the request ceiling separate when the Redis grace is shorter.
    WaitForCapacityWithLimits {
        redis_degraded: StdDuration,
        request_remaining: StdDuration,
    },
    WaitForCapacityMax(StdDuration),
}

impl AcquireMode {
    pub(crate) fn with_remaining_wait(self, remaining: StdDuration) -> Self {
        let mode = match self {
            Self::WaitForCapacity => Self::WaitForCapacityMax(remaining),
            Self::WaitForCapacityMax(limit) => Self::WaitForCapacityMax(limit.min(remaining)),
            Self::FailFastOnCapacityWaitForRedis(limit) => {
                Self::FailFastOnCapacityWaitForRedis(limit.min(remaining))
            }
            Self::WaitForCapacityRedisDegradedMax(limit) => Self::WaitForCapacityWithLimits {
                redis_degraded: limit.min(remaining),
                request_remaining: remaining,
            },
            Self::WaitForCapacityWithLimits {
                redis_degraded,
                request_remaining,
            } => Self::WaitForCapacityWithLimits {
                redis_degraded: redis_degraded.min(remaining),
                request_remaining: request_remaining.min(remaining),
            },
            Self::FailFastOnCapacity => Self::FailFastOnCapacity,
        };
        match mode {
            Self::WaitForCapacityMax(limit)
            | Self::FailFastOnCapacityWaitForRedis(limit)
            | Self::WaitForCapacityWithLimits {
                redis_degraded: limit,
                ..
            } if limit.is_zero() => Self::FailFastOnCapacity,
            _ => mode,
        }
    }

    pub(super) fn is_fail_fast(self) -> bool {
        matches!(
            self,
            Self::FailFastOnCapacity | Self::FailFastOnCapacityWaitForRedis(_)
        )
    }

    /// Whether a request in this mode queues for a busy credential instead of giving up.
    pub(crate) fn waits_for_capacity(self) -> bool {
        !self.is_fail_fast()
    }

    pub(super) fn is_redis_degraded_fail_fast(self) -> bool {
        matches!(self, Self::FailFastOnCapacity)
    }

    pub(super) fn max_wait_override(self) -> Option<StdDuration> {
        match self {
            Self::FailFastOnCapacityWaitForRedis(duration) | Self::WaitForCapacityMax(duration) => {
                Some(duration)
            }
            _ => None,
        }
    }

    pub(super) fn cooldown_remaining(self) -> Option<StdDuration> {
        match self {
            Self::WaitForCapacityWithLimits {
                request_remaining, ..
            } => Some(request_remaining),
            _ => None,
        }
    }

    pub(super) fn redis_degraded_max_wait_override(self) -> Option<StdDuration> {
        match self {
            Self::FailFastOnCapacityWaitForRedis(duration)
            | Self::WaitForCapacityRedisDegradedMax(duration) => Some(duration),
            Self::WaitForCapacityWithLimits { redis_degraded, .. } => Some(redis_degraded),
            _ => None,
        }
    }
}

#[cfg(test)]
mod acquire_mode_tests {
    use super::*;

    #[test]
    fn exhausted_wait_only_allows_immediate_capacity_and_redis_selection() {
        for mode in [
            AcquireMode::WaitForCapacity,
            AcquireMode::WaitForCapacityMax(StdDuration::from_secs(5)),
            AcquireMode::FailFastOnCapacity,
            AcquireMode::FailFastOnCapacityWaitForRedis(StdDuration::from_secs(5)),
            AcquireMode::WaitForCapacityRedisDegradedMax(StdDuration::from_secs(5)),
        ] {
            let clamped = mode.with_remaining_wait(StdDuration::ZERO);
            assert_eq!(clamped, AcquireMode::FailFastOnCapacity);
            assert!(!clamped.waits_for_capacity());
            assert!(clamped.is_redis_degraded_fail_fast());
        }
        for mode in [
            AcquireMode::WaitForCapacityMax(StdDuration::ZERO),
            AcquireMode::FailFastOnCapacityWaitForRedis(StdDuration::ZERO),
            AcquireMode::WaitForCapacityRedisDegradedMax(StdDuration::ZERO),
        ] {
            assert_eq!(
                mode.with_remaining_wait(StdDuration::from_secs(5)),
                AcquireMode::FailFastOnCapacity
            );
        }
    }

    #[test]
    fn redis_grace_never_becomes_the_request_limit_on_repeated_clamping() {
        let grace = StdDuration::from_millis(250);
        let remaining = StdDuration::from_secs(3);
        let mode = AcquireMode::WaitForCapacityRedisDegradedMax(grace)
            .with_remaining_wait(StdDuration::from_secs(30))
            .with_remaining_wait(remaining)
            .with_remaining_wait(StdDuration::from_secs(10));
        assert_eq!(mode.max_wait_override(), None);
        assert_eq!(mode.cooldown_remaining(), Some(remaining));
        assert_eq!(mode.redis_degraded_max_wait_override(), Some(grace));
        assert_eq!(
            mode.with_remaining_wait(StdDuration::ZERO),
            AcquireMode::FailFastOnCapacity
        );
    }

    #[test]
    fn positive_wait_preserves_stricter_capacity_and_redis_modes() {
        let short = StdDuration::from_millis(25);
        let long = StdDuration::from_secs(5);
        for (original, expected) in [
            (
                AcquireMode::WaitForCapacity,
                AcquireMode::WaitForCapacityMax(short),
            ),
            (
                AcquireMode::WaitForCapacityMax(long),
                AcquireMode::WaitForCapacityMax(short),
            ),
            (
                AcquireMode::FailFastOnCapacity,
                AcquireMode::FailFastOnCapacity,
            ),
            (
                AcquireMode::FailFastOnCapacityWaitForRedis(long),
                AcquireMode::FailFastOnCapacityWaitForRedis(short),
            ),
            (
                AcquireMode::WaitForCapacityRedisDegradedMax(long),
                AcquireMode::WaitForCapacityWithLimits {
                    redis_degraded: short,
                    request_remaining: short,
                },
            ),
        ] {
            assert_eq!(original.with_remaining_wait(short), expected);
            assert_eq!(expected.with_remaining_wait(long), expected);
        }
    }
}
