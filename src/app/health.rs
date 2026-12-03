#[allow(unused_imports)]
use super::*;

#[derive(Default)]
pub(crate) struct RuntimeEventHealth {
    pub(crate) redis_events_connected: AtomicBool,
    pub(crate) last_event_at_ms: AtomicI64,
    pub(crate) last_subscribe_error_at_ms: AtomicI64,
}

impl RuntimeEventHealth {
    pub(crate) fn mark_connected(&self) {
        self.redis_events_connected.store(true, Ordering::Release);
    }

    pub(crate) fn mark_disconnected(&self) {
        self.redis_events_connected.store(false, Ordering::Release);
    }

    pub(crate) fn mark_event(&self) {
        self.last_event_at_ms
            .store(Utc::now().timestamp_millis(), Ordering::Release);
    }

    pub(crate) fn mark_subscribe_error(&self) {
        self.last_subscribe_error_at_ms
            .store(Utc::now().timestamp_millis(), Ordering::Release);
        self.mark_disconnected();
    }
}

pub(crate) struct AppHealthState {
    pub(crate) postgres_store: Arc<PostgresStore>,
    pub(crate) redis_store: Arc<RedisStore>,
    pub(crate) runtime_events: Arc<RuntimeEventHealth>,
    pub(crate) account_manager: Option<Arc<DispatchManager>>,

    pub(crate) postgres_health: DependencyHealth,
    pub(crate) redis_health: DependencyHealth,
}

/// Last successful readiness check of one dependency; see [`READYZ_DEPENDENCY_GRACE`].
pub(crate) struct DependencyHealth {
    pub(crate) origin: Instant,
    /// Milliseconds since `origin` of the last successful check.
    pub(crate) last_ok_ms: AtomicU64,
}

impl DependencyHealth {
    /// Starts healthy: the process only gets here after connecting to the dependency.
    pub(crate) fn new() -> Self {
        Self {
            origin: Instant::now(),
            last_ok_ms: AtomicU64::new(0),
        }
    }

    /// Records one check and answers whether the dependency counts as ready.
    pub(crate) fn observe(&self, ok: bool, now: Instant) -> bool {
        let now_ms = now.saturating_duration_since(self.origin).as_millis() as u64;
        if ok {
            self.last_ok_ms.fetch_max(now_ms, Ordering::AcqRel);
            return true;
        }
        let last_ok_ms = self.last_ok_ms.load(Ordering::Acquire);
        now_ms.saturating_sub(last_ok_ms) < READYZ_DEPENDENCY_GRACE.as_millis() as u64
    }
}

/// Queued requests with no dispatch for this long mean the scheduler is not moving.

pub(crate) fn create_health_router(state: Arc<AppHealthState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(state)
}

/// Unauthenticated liveness probe; it deliberately does not name the service.
pub(crate) async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

pub(crate) async fn readyz(State(state): State<Arc<AppHealthState>>) -> impl IntoResponse {
    // Bounded: a health check that hangs on a stuck pool or a half-open Redis connection looks
    // like the whole process is down to the orchestrator.
    let (postgres_ok, redis_ok) = tokio::join!(
        async {
            tokio::time::timeout(READYZ_DEPENDENCY_TIMEOUT, state.postgres_store.ping())
                .await
                .is_ok_and(|result| result.is_ok())
        },
        async {
            tokio::time::timeout(READYZ_DEPENDENCY_TIMEOUT, state.redis_store.ping())
                .await
                .is_ok_and(|result| result.is_ok())
        },
    );
    let now = Instant::now();
    let postgres_ok = state.postgres_health.observe(postgres_ok, now);
    let redis_ok = state.redis_health.observe(redis_ok, now);
    let redis_events_connected = state
        .runtime_events
        .redis_events_connected
        .load(Ordering::Acquire);
    let ready = postgres_ok && redis_ok && redis_events_connected;
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    let dispatch = match state.account_manager.as_ref() {
        Some(manager) => Some(manager.dispatch_status().await),
        None => None,
    };

    (
        status,
        Json(json!({
            "status": if ready { "ready" } else { "not_ready" },
            "checks": {
                "postgres": postgres_ok,
                "redis": redis_ok,
                "redisRuntimeEvents": redis_events_connected,
            },
            "dispatch": readyz_dispatch_value(dispatch),
            "runtimeLagMs": common::runtime_lag::global().recent_max().as_millis() as u64,
            "lastRedisRuntimeEventAtMs": state.runtime_events.last_event_at_ms.load(Ordering::Acquire),
            "lastRedisSubscribeErrorAtMs": state.runtime_events.last_subscribe_error_at_ms.load(Ordering::Acquire)
        })),
    )
}

pub(crate) fn readyz_dispatch_value(dispatch: Option<accounts::DispatchStatus>) -> Value {
    serde_json::to_value(dispatch).expect("dispatch status contains JSON values")
}
