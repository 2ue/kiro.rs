//! 启动装配（原 `main.rs` 的 `async_main` 与辅助函数，docs/platform-refactor/06-优化清单.md O11）。

mod cli;
mod health;
mod runtime_events;
mod shutdown;
mod stages;
mod startup;

#[allow(unused_imports)]
pub(crate) use cli::*;
#[allow(unused_imports)]
pub(crate) use health::*;
#[allow(unused_imports)]
pub(crate) use runtime_events::*;
#[allow(unused_imports)]
pub(crate) use shutdown::*;
#[allow(unused_imports)]
pub(crate) use startup::*;

#[allow(unused_imports)]
use crate::{
    account, admin, anthropic, common, config, diagnostics, http_client, migration, model, storage,
    token, ui,
};
use std::{
    future::{Future, IntoFuture},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration as StdDuration, Instant},
};

use crate::account::AccountManager;
use crate::common::auth::RequestApiKeyStore;
use crate::config::Config;
use crate::config::arg::{Args, Command, MaintenanceCommand};
use crate::storage::postgres::{PostgresStore, PostgresUsageLifecycleGuard, PostgresUsageStore};
use crate::storage::redis_cache::RedisStore;
use crate::storage::usage_demo_seed::seed_usage_demo;
use anyhow::Context as _;
use axum::serve::ListenerExt as _;
use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use chrono::Utc;
use clap::Parser;
use futures::StreamExt;
use serde_json::{Value, json};

pub(crate) const STARTUP_DEPENDENCY_MAX_WAIT: StdDuration = StdDuration::from_secs(60);
// `docker stop` sends SIGKILL 10 seconds after SIGTERM by default. Everything below has to fit
// in that window, or the usage records still queued in memory are lost: by default at most 5 s
// for HTTP connections to drain (queued requests answer at once, see `begin_shutdown`), then at
// most 4 s for background work, with the usage writers drained first. Streams still running
// when the drain ends are cut, so deployments with a longer grace period raise the drain with
// `CLAUDE_POOL_HTTP_DRAIN_SECS` (grace period minus about 10 s).
pub(crate) const SERVER_GRACEFUL_SHUTDOWN_TIMEOUT: StdDuration = StdDuration::from_secs(5);
pub(crate) const SERVER_GRACEFUL_SHUTDOWN_MAX: StdDuration = StdDuration::from_secs(600);

pub(crate) fn server_graceful_shutdown_timeout() -> StdDuration {
    std::env::var("CLAUDE_POOL_HTTP_DRAIN_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(StdDuration::from_secs)
        .map(|drain| drain.min(SERVER_GRACEFUL_SHUTDOWN_MAX))
        .unwrap_or(SERVER_GRACEFUL_SHUTDOWN_TIMEOUT)
}
pub(crate) const BACKGROUND_SHUTDOWN_TIMEOUT: StdDuration = StdDuration::from_secs(2);
pub(crate) const BACKGROUND_DRAIN_TIMEOUT: StdDuration = StdDuration::from_secs(3);
pub(crate) const BACKGROUND_SHUTDOWN_TOTAL_TIMEOUT: StdDuration = StdDuration::from_secs(4);
pub(crate) const READYZ_DEPENDENCY_TIMEOUT: StdDuration = StdDuration::from_millis(500);
/// A dependency check that misses its timeout is only reported as not ready once the dependency
/// has had no successful check for this long. Under full load a ping waits behind the requests
/// sharing its connection pool, and one slow answer is a busy dependency, not a down one.
pub(crate) const READYZ_DEPENDENCY_GRACE: StdDuration = StdDuration::from_secs(10);
pub(crate) const ABORTED_TASK_JOIN_TIMEOUT: StdDuration = StdDuration::from_secs(1);
pub(crate) const OBSERVABILITY_REDIS_CONNECT_TIMEOUT: StdDuration = StdDuration::from_secs(5);

/// tokio 工作线程与 blocking 线程栈大小。
///
/// 消息处理链的 async 状态机在 poll 时占用大量栈：实测 debug 构建单个请求约需 2.1 MiB，
/// 超过 tokio 默认的 2 MiB 直接栈溢出；release 构建约 0.5~1 MiB，余量也不足 2 倍。
/// 栈空间按需提交物理页，调大只增加虚拟地址预留，不增加常驻内存。
pub(crate) const RUNTIME_THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;

/// 原 `async_main`：按原顺序执行各启动阶段。
pub(crate) async fn run() {
    let Some(s_cli) = stages::cli().await else {
        return;
    };
    let s_storage = stages::storage(s_cli.file_config).await;
    let s_services = stages::services(
        &s_storage.postgres_store,
        &s_storage.redis_store,
        &s_storage.config,
        &s_storage.observability_redis_store,
        &s_storage.usage_postgres_store,
    )
    .await;
    let s_dispatch = stages::dispatch(
        &s_storage.postgres_store,
        &s_storage.redis_store,
        &s_storage.config,
        &s_storage.usage_postgres_store,
        &s_services.request_api_key_store,
        &s_services.request_admission,
        &s_services.usage_recorder,
        &s_services.pricing_catalog,
        &s_services.model_capabilities,
    )
    .await;
    let s_router = stages::router(
        &s_storage.postgres_store,
        &s_storage.redis_store,
        &s_storage.config,
        &s_storage.observability_redis_store,
        &s_services.request_api_key_store,
        &s_services.request_admission,
        s_services.proxy_config,
        &s_services.usage_recorder,
        &s_services.prompt_cache,
        &s_services.prompt_cache_creation_controller,
        &s_services.pricing_catalog,
        &s_services.model_capabilities,
        &s_dispatch.runtime,
        &s_dispatch.account_manager,
        &s_dispatch.admin_api_key_store,
        &s_dispatch.runtime_event_health,
    )
    .await;
    stages::serve(
        s_storage.usage_runtime_guard,
        &s_storage.config,
        &s_services.request_api_key_store,
        &s_services.usage_recorder,
        &s_dispatch.account_manager,
        &s_dispatch.runtime_event_health,
        s_dispatch.runtime_event_listener,
        s_dispatch.audit_retention_task,
        s_dispatch.usage_retention_task,
        s_dispatch.quality_sample_retention_task,
        s_dispatch.startup_pricing_sync_task,
        s_router.app,
    )
    .await;
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn readyz_without_manager_has_null_dispatch() {
        assert_eq!(readyz_dispatch_value(None), Value::Null);
    }

    #[test]
    fn readyz_idle_manager_dispatch_is_progressing() {
        let counters = account::DispatchCounters::default();
        let value = readyz_dispatch_value(Some(counters.snapshot(Some(0), 0)));
        assert_eq!(value["queuedRequests"], 0);
        assert_eq!(value["progressing"], true);
        assert_eq!(value["dispatchedTotal"], 0);
        assert_eq!(value["globalInFlight"], 0);
        assert_eq!(value["coordinatorAdmissionSaturated"], 0);
        assert_eq!(value["dispatchRatePerSec"], 0.0);
        assert_eq!(value["secsSinceLastDispatch"], Value::Null);
        assert_eq!(
            readyz_dispatch_value(Some(counters.snapshot(None, 0)))["queuedRequests"],
            Value::Null
        );
    }

    /// A slow check right after a good one keeps the dependency ready; only failing for the
    /// whole grace period makes it not ready, and one success brings it back.
    #[test]
    fn readiness_tolerates_a_slow_dependency_check_within_the_grace_period() {
        let health = DependencyHealth::new();
        let start = health.origin;
        assert!(health.observe(true, start + StdDuration::from_secs(1)));
        assert!(health.observe(false, start + StdDuration::from_secs(2)));
        assert!(health.observe(false, start + StdDuration::from_millis(10_900)));
        assert!(!health.observe(false, start + StdDuration::from_secs(11)));
        assert!(health.observe(true, start + StdDuration::from_secs(12)));
        assert!(health.observe(false, start + StdDuration::from_secs(13)));
    }

    #[test]
    fn remaining_shutdown_budget_caps_each_stage_and_expires() {
        let future_deadline = Instant::now() + StdDuration::from_secs(1);
        assert_eq!(
            remaining_shutdown_budget(future_deadline, StdDuration::from_millis(10)),
            StdDuration::from_millis(10)
        );

        let expired_deadline = Instant::now()
            .checked_sub(StdDuration::from_millis(1))
            .expect("Instant supports a one millisecond subtraction");
        assert_eq!(
            remaining_shutdown_budget(expired_deadline, StdDuration::from_secs(1)),
            StdDuration::ZERO
        );
    }

    #[test]
    fn postgres_startup_retry_classifier_retries_io_but_not_migration_invariants() {
        let io_error = anyhow::Error::new(sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "fixture connection refused",
        )));
        assert!(postgres_startup_error_is_retryable(&io_error));

        let checksum_error =
            anyhow::anyhow!("schema migration credential-storage-revision-v1 checksum mismatch");
        assert!(!postgres_startup_error_is_retryable(&checksum_error));
    }

    #[tokio::test]
    async fn startup_dependency_retry_stops_immediately_for_non_retryable_errors() {
        let attempts = AtomicUsize::new(0);
        let error = retry_startup_dependency(
            "fixture",
            StdDuration::from_secs(60),
            || {
                attempts.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), anyhow::Error>(anyhow::anyhow!("fixture deterministic failure")) }
            },
            |_| false,
        )
        .await
        .unwrap_err();

        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(error.to_string().contains("初始化失败且不可重试"));
        assert!(format!("{error:#}").contains("fixture deterministic failure"));
    }

    #[tokio::test]
    async fn startup_dependency_retry_recovers_from_transient_errors() {
        let attempts = AtomicUsize::new(0);
        let value = retry_startup_dependency(
            "fixture",
            StdDuration::from_secs(5),
            || {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if attempt < 3 {
                        anyhow::bail!("fixture transient failure")
                    }
                    Ok(42)
                }
            },
            |_| true,
        )
        .await
        .unwrap();

        assert_eq!(value, 42);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }
}
