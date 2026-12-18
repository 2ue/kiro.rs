//! 调度权威实现；先物理迁移原 account，再按职责簇拆分。

pub(crate) mod chunk_facts;
pub(crate) mod early_commit;
mod route_request;
pub(crate) mod sse;
pub(crate) mod stream;
pub use route_request::{DispatchFeatureFlags, DispatchRequest, DispatchServices, RequestContext};

use crate::common::contracts::errors::{
    ErrorClassifierConfig, PublicError, UpstreamFailure as AccountError,
};
use crate::models::support::normalize_account_support_candidates_for_platform;

use crate::common::contracts::platform::Platform;
use crate::common::contracts::upstream_usage::ObservedUpstreamUsage as UpstreamUsage;
#[cfg(test)]
use crate::common::contracts::upstream_usage::RawUsageSource;
#[cfg(test)]
use crate::platform::claude::upstream::test_support::{
    CLAUDE_CODE_MIMIC_BETA_HEADER, sanitize_anthropic_body_for_beta_header,
    sync_claude_code_session_header,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    future::Future,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use crate::common::contracts::debug::{
    ExternalUsageDebugUsageCandidate, ExternalWireDebugSseSemanticSummary,
};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt};
use parking_lot::Mutex as SyncMutex;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, timeout};

use crate::{
    billing::account_billing::{AccountBilling, AccountUsageSnapshot},
    common::contracts::{
        payload::{PayloadByteBreakdown, PayloadGuardReport},
        usage::CacheUsage,
    },
    common::inference_attempt_budget::{InferenceAttemptKind, InferenceAttemptRejection},
    common::storage_task::{spawn_best_effort_storage_task, spawn_critical_storage_task},
    common::{
        capacity_signal::{CapacitySignal, CapacityWaiter},
        upstream_error::RawUpstreamError,
    },
    config::PayloadGuardConfig,
    config::{
        AccountsConfig, CapacityMode, ModelMappingRule, ModelUnavailableCooldownMode,
        PromptCacheStrategyType, RouteRuleMode, StreamResponseMode, route_rule_matches,
    },
    http_client::{HttpSendError, response_bytes_with_limit_and_body_timeout},
    models::mapping::{
        ModelProcessingConfig, ModelProcessingError, ModelProcessingInput, process_model,
    },
    storage::{
        account_events::{
            AccountEvent, AccountEventKind, AccountEventThrottle, AccountSource,
            account_disable_event, record_account_event,
        },
        postgres::{AccountQualitySampleRow, PostgresStore},
        redis::{
            AccountCoordinatorGuardError, AccountCoordinatorGuardState, AccountCoordinatorSnapshot,
            AccountCoordinatorSnapshotRequest,
            AccountLeaseAcquireResult as RedisAccountLeaseAcquireResult,
            AccountLeaseReleaseRequest, AccountQualityState, RedisStore, account_quality_key,
        },
    },
    usage::{
        AccountAttempt, UsageLatencyTrace, UsagePublicError, UsageRecord, UsageRecordStatus,
        UsageRouteKind, UsageRouteSubtype, UsageSource,
    },
};

use crate::accounts::*;
use crate::common::public_error as envelope;
// 请求协议净化在后续接入body_features trait，此处仅保当前实现路径。
#[cfg(test)]
use crate::platform::claude::features::history_sanitize::RESPONSE_PROTOCOL_CONTAMINATION_DETAIL;

#[path = "body_route.rs"]
mod body_pipeline;
mod early_commit_route;
#[path = "model_route.rs"]
mod model_pipeline;
#[path = "response_model_route.rs"]
mod response_model;
#[path = "retry_route.rs"]
mod retry_pipeline;
#[path = "usage_projection_route.rs"]
mod usage_projection;
#[path = "zero_usage_route.rs"]
mod zero_usage_repair;

use early_commit_route::EarlyCommitTaskGuard;
pub use early_commit_route::ExternalEarlyCommitDownstream;
use early_commit_route::{EarlyCommitResponseReady, EarlyCommitTail, early_commit_response};
use usage_projection::ExternalUsageProjectionContext;

#[cfg(test)]
use crate::platform::claude::{
    probe::{probe_raw_messages_body, raw_messages_body_hints, rewrite_raw_top_level_model},
    types::MessagesRequest,
};

const ACCOUNT_SELECTION_POSTGRES_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) struct DispatchRequestPreparationCache {
    known_tool_names: OnceLock<Arc<Vec<String>>>,
    usage_projection_template:
        OnceLock<Option<Arc<usage_projection::ExternalUsageProjectionTemplate>>>,
    #[cfg(test)]
    operation_counts: ExternalRequestPreparationOperationCountState,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ExternalRequestPreparationOperationCounts {
    pub(crate) raw_payload_parses: u64,
    pub(crate) known_tool_name_builds: u64,
    pub(crate) usage_projection_builds: u64,
}

#[cfg(test)]
#[derive(Default)]
struct ExternalRequestPreparationOperationCountState {
    known_tool_name_builds: AtomicU64,
    usage_projection_builds: AtomicU64,
}

impl DispatchRequestPreparationCache {
    fn record_known_tool_name_build(&self) {
        #[cfg(test)]
        self.operation_counts
            .known_tool_name_builds
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_usage_projection_build(&self) {
        #[cfg(test)]
        self.operation_counts
            .usage_projection_builds
            .fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn operation_counts(&self) -> ExternalRequestPreparationOperationCounts {
        ExternalRequestPreparationOperationCounts {
            raw_payload_parses: 0,
            known_tool_name_builds: self
                .operation_counts
                .known_tool_name_builds
                .load(Ordering::Relaxed),
            usage_projection_builds: self
                .operation_counts
                .usage_projection_builds
                .load(Ordering::Relaxed),
        }
    }
}

fn external_route_projection_cache(
    route: &DispatchRequest,
) -> Option<crate::platform::request_cache::ProjectionRequestCache> {
    route
        .request_cache()
        .projection_cache(&route.ctx.facts, &route.effective_raw_body)
}

#[derive(Clone)]
pub struct DispatchManager {
    postgres: Arc<PostgresStore>,
    redis: Arc<RedisStore>,
    instance_id: String,
    dispatch_counters: Arc<DispatchCounters>,
    proxy_clients: Arc<SyncMutex<HashMap<String, reqwest::Client>>>,
    client: reqwest::Client,
    http1_title_case_client: reqwest::Client,
    native_tls_client: reqwest::Client,
    native_tls_http1_title_case_client: reqwest::Client,
    capacity_signals: Arc<HashMap<Platform, Arc<CapacitySignal>>>,
    #[cfg(test)]
    availability_cache: Arc<SyncMutex<Option<CachedPoolAvailabilitySnapshot>>>,
    static_pool_snapshot: Arc<SyncMutex<Option<CachedStaticPoolSnapshot>>>,
    static_pool_snapshot_generation: Arc<AtomicU64>,
    static_pool_snapshot_refresh_lock: Arc<AsyncMutex<()>>,
    authoritative_pool_snapshot: Arc<SyncMutex<Option<CachedAuthoritativePoolSnapshot>>>,
    authoritative_pool_snapshot_refresh_lock: Arc<AsyncMutex<()>>,
    authoritative_pool_snapshot_changed: Arc<Notify>,
    selection_runtime_snapshot: Arc<SyncMutex<Option<CachedSelectionRuntimeSnapshot>>>,
    selection_runtime_snapshot_refresh_lock: Arc<AsyncMutex<()>>,
    static_pool_snapshot_fresh_ttl: Duration,
    static_pool_snapshot_stale_ttl: Duration,
    static_pool_snapshot_failure_retry: Duration,
    static_pool_snapshot_refresh_timeout: Duration,
    /// PG query bound and caller wait bound for the authoritative snapshot. Production uses
    /// the constants; tests that hold a table lock raise them so the refresh cannot time out
    /// while the test is still releasing the lock.
    authoritative_pool_snapshot_query_timeout: Duration,
    authoritative_pool_snapshot_wait_timeout: Duration,
    #[cfg(test)]
    static_pool_snapshot_pg_loads: Arc<AtomicU64>,
    #[cfg(test)]
    static_pool_snapshot_background_refreshes: Arc<AtomicU64>,
    #[cfg(test)]
    static_pool_snapshot_background_in_flight: Arc<AtomicU64>,
    #[cfg(test)]
    authoritative_pool_snapshot_pg_loads: Arc<AtomicU64>,
    coordinator_breaker: Arc<AccountCoordinatorBreaker>,
    selection_breaker: Arc<AccountSelectionBreaker>,
    selection_saturated: Arc<AtomicU64>,
    dispatch_fence_flights: Arc<SyncMutex<DispatchFenceFlights>>,
    #[cfg(test)]
    dispatch_fence_pg_loads: Arc<AtomicU64>,
    #[cfg(test)]
    dispatch_after_prepare_gate: Arc<SyncMutex<Option<Arc<TestDispatchAfterPrepareGate>>>>,
    #[cfg(test)]
    authoritative_refresh_end_gate: Arc<SyncMutex<Option<Arc<TestDispatchAfterPrepareGate>>>>,
    observed_pool_data_generation: Arc<AtomicU64>,
    success_reset_recent: Arc<SyncMutex<HashMap<u64, Instant>>>,
    success_reset_semaphore: Arc<Semaphore>,
    quality_sample_semaphore: Arc<Semaphore>,
    /// 冷却 / 观察期落审计的节流：同一账号同一原因 60 秒内只记一次。
    account_event_throttle: Arc<AccountEventThrottle>,
    /// 质量采样快照落库的节流：每账号每 60 秒最多一行。
    quality_history_throttle: Arc<AccountEventThrottle>,
    #[cfg(test)]
    success_reset_tasks_started: Arc<AtomicU64>,
    #[cfg(test)]
    success_reset_tasks_in_flight: Arc<AtomicU64>,
    coordinator_reconcile_lock: Arc<AsyncMutex<()>>,
    coordinator_epoch: Arc<SyncMutex<Option<String>>>,
    coordinator_run_id: Arc<SyncMutex<Option<String>>>,
    coordinator_probe_required: Arc<AtomicBool>,
    coordinator_next_probe_ms: Arc<AtomicU64>,
    coordinator_recovery_grace: Duration,
    release_dispatcher: Arc<AccountReleaseDispatcher>,
    local_account_concurrency_gates: Arc<lease::LocalAccountConcurrencyGates>,
    local_global_concurrency_gates: Arc<HashMap<Platform, Arc<lease::LocalConcurrencyGate>>>,
    local_mutation_dispatch_trust: Arc<SyncMutex<HashMap<(u64, u64), Instant>>>,
}

type DispatchFenceFlights = HashMap<(u64, u64), Arc<PoolDispatchFenceFlight>>;
impl DispatchManager {
    pub fn new(postgres: Arc<PostgresStore>, redis: Arc<RedisStore>) -> Self {
        let capacity_signals = Arc::new(
            Platform::ALL
                .into_iter()
                .map(|platform| (platform, Arc::new(CapacitySignal::default())))
                .collect::<HashMap<_, _>>(),
        );
        let selection_runtime_snapshot = Arc::new(SyncMutex::new(None));
        let release_dispatcher = AccountReleaseDispatcher::new(
            redis.clone(),
            capacity_signals.clone(),
            selection_runtime_snapshot.clone(),
        );
        Self {
            postgres,
            redis,
            instance_id: uuid::Uuid::new_v4().to_string(),
            dispatch_counters: Arc::new(DispatchCounters::default()),
            proxy_clients: Arc::new(SyncMutex::new(HashMap::new())),
            client: account_reqwest_client(AccountWireProfile::Default, AccountTlsProfile::Default),
            http1_title_case_client: account_reqwest_client(
                AccountWireProfile::Http1TitleCase,
                AccountTlsProfile::Default,
            ),
            native_tls_client: account_reqwest_client(
                AccountWireProfile::Default,
                AccountTlsProfile::NativeTls,
            ),
            native_tls_http1_title_case_client: account_reqwest_client(
                AccountWireProfile::Http1TitleCase,
                AccountTlsProfile::NativeTls,
            ),
            capacity_signals,
            #[cfg(test)]
            availability_cache: Arc::new(SyncMutex::new(None)),
            static_pool_snapshot: Arc::new(SyncMutex::new(None)),
            static_pool_snapshot_generation: Arc::new(AtomicU64::new(0)),
            static_pool_snapshot_refresh_lock: Arc::new(AsyncMutex::new(())),
            authoritative_pool_snapshot: Arc::new(SyncMutex::new(None)),
            authoritative_pool_snapshot_refresh_lock: Arc::new(AsyncMutex::new(())),
            authoritative_pool_snapshot_changed: Arc::new(Notify::new()),
            selection_runtime_snapshot,
            selection_runtime_snapshot_refresh_lock: Arc::new(AsyncMutex::new(())),
            static_pool_snapshot_fresh_ttl: ACCOUNT_STATIC_SNAPSHOT_FRESH_TTL,
            static_pool_snapshot_stale_ttl: ACCOUNT_STATIC_SNAPSHOT_STALE_TTL,
            static_pool_snapshot_failure_retry: ACCOUNT_STATIC_SNAPSHOT_FAILURE_RETRY,
            static_pool_snapshot_refresh_timeout: ACCOUNT_STATIC_SNAPSHOT_REFRESH_TIMEOUT,
            authoritative_pool_snapshot_query_timeout: ACCOUNT_SELECTION_POSTGRES_TIMEOUT,
            authoritative_pool_snapshot_wait_timeout: ACCOUNT_AUTHORITATIVE_SNAPSHOT_WAIT_TIMEOUT,
            #[cfg(test)]
            static_pool_snapshot_pg_loads: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            static_pool_snapshot_background_refreshes: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            static_pool_snapshot_background_in_flight: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            authoritative_pool_snapshot_pg_loads: Arc::new(AtomicU64::new(0)),
            coordinator_breaker: Arc::new(AccountCoordinatorBreaker::default()),
            selection_breaker: Arc::new(AccountSelectionBreaker::default()),
            selection_saturated: Arc::new(AtomicU64::new(0)),
            dispatch_fence_flights: Arc::new(SyncMutex::new(HashMap::new())),
            #[cfg(test)]
            dispatch_fence_pg_loads: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            dispatch_after_prepare_gate: Arc::new(SyncMutex::new(None)),
            #[cfg(test)]
            authoritative_refresh_end_gate: Arc::new(SyncMutex::new(None)),
            observed_pool_data_generation: Arc::new(AtomicU64::new(0)),
            success_reset_recent: Arc::new(SyncMutex::new(HashMap::new())),
            success_reset_semaphore: Arc::new(Semaphore::new(ACCOUNT_SUCCESS_RESET_MAX_TASKS)),
            quality_sample_semaphore: Arc::new(Semaphore::new(ACCOUNT_QUALITY_SAMPLE_MAX_TASKS)),
            account_event_throttle: Arc::new(AccountEventThrottle::default()),
            quality_history_throttle: Arc::new(AccountEventThrottle::default()),
            #[cfg(test)]
            success_reset_tasks_started: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            success_reset_tasks_in_flight: Arc::new(AtomicU64::new(0)),
            coordinator_reconcile_lock: Arc::new(AsyncMutex::new(())),
            coordinator_epoch: Arc::new(SyncMutex::new(None)),
            coordinator_run_id: Arc::new(SyncMutex::new(None)),
            coordinator_probe_required: Arc::new(AtomicBool::new(true)),
            coordinator_next_probe_ms: Arc::new(AtomicU64::new(0)),
            coordinator_recovery_grace: Duration::from_secs(
                ACCOUNT_COORDINATOR_RECOVERY_GRACE_SECS,
            ),
            release_dispatcher,
            local_account_concurrency_gates: Arc::new(std::array::from_fn(|_| {
                SyncMutex::new(HashMap::new())
            })),
            local_global_concurrency_gates: Arc::new(
                Platform::ALL
                    .into_iter()
                    .map(|platform| (platform, Arc::new(lease::LocalConcurrencyGate::default())))
                    .collect(),
            ),
            local_mutation_dispatch_trust: Arc::new(SyncMutex::new(HashMap::new())),
        }
    }

    fn forget_account_dispatch_counter(&self, account_id: u64) {
        self.dispatch_counters
            .per_account
            .lock()
            .remove(&account_id);
    }

    pub fn account_dispatched_total(&self, account_id: u64) -> u64 {
        self.dispatch_counters
            .per_account
            .lock()
            .get(&account_id)
            .map(|count| count.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    fn capacity_signal(&self, platform: Platform) -> Arc<CapacitySignal> {
        self.capacity_signals
            .get(&platform)
            .expect("registered platform capacity signal")
            .clone()
    }

    fn notify_capacity_state_changed(&self) {
        for signal in self.capacity_signals.values() {
            signal.notify_state_changed();
        }
    }

    pub async fn dispatch_status(&self) -> DispatchStatus {
        let queued = timeout(Duration::from_millis(500), async {
            let mut total = 0u32;
            for platform in self.capacity_signals.keys() {
                total =
                    total.saturating_add(self.redis.account_dispatch_queue_size(*platform).await?);
            }
            Ok::<_, anyhow::Error>(total)
        })
        .await
        .ok()
        .and_then(Result::ok);
        let mut status = self
            .dispatch_counters
            .snapshot(queued, self.release_dispatcher.pending_len());
        status.coordinator_admission_saturated = self
            .coordinator_breaker
            .stats
            .saturated
            .load(Ordering::Relaxed);
        status
    }

    pub async fn status_summary(&self, accounts: &[AccountStatus]) -> AccountsSummary {
        let dispatch = self.dispatch_status().await;
        AccountsSummary {
            total: accounts.len(),
            enabled: accounts
                .iter()
                .filter(|status| status.account.enabled)
                .count(),
            dispatchable: accounts.iter().filter(|status| status.dispatchable).count(),
            in_cooldown: accounts
                .iter()
                .filter(|status| status.cooldown_remaining_secs > 0)
                .count(),
            auto_disabled: accounts
                .iter()
                .filter(|status| status.account.auto_disabled)
                .count(),
            in_flight_total: accounts
                .iter()
                .map(|status| u64::from(status.in_flight))
                .sum(),
            global_in_flight: dispatch.global_in_flight,
            queued_requests: dispatch.queued_requests,
        }
    }

    pub async fn status_summary_for_platform(
        &self,
        accounts: &[AccountStatus],
        platform: Option<Platform>,
    ) -> anyhow::Result<AccountsSummary> {
        let Some(platform) = platform else {
            return Ok(self.status_summary(accounts).await);
        };
        let mut summary = self.status_summary(accounts).await;
        let queued = timeout(
            Duration::from_millis(500),
            self.redis.account_dispatch_queue_size(platform),
        )
        .await
        .ok()
        .and_then(Result::ok);
        let epoch = self.account_coordination_epoch().await?;
        let snapshot = self
            .redis
            .account_coordinator_snapshots(
                platform,
                &[crate::storage::redis::AccountCoordinatorSnapshotRequest {
                    pool_id: 0,
                    cooldown_keys: Vec::new(),
                    transient_failure_key: "account:0:transient_failures".into(),
                    quality_key: None,
                }],
                None,
                &epoch,
            )
            .await?
            .pop()
            .ok_or_else(|| anyhow::anyhow!("missing platform capacity snapshot"))?;
        summary.global_in_flight = u64::from(snapshot.capacity.global_in_flight_requests);
        summary.queued_requests = queued;
        Ok(summary)
    }

    pub async fn status(&self, config: &AccountsConfig) -> anyhow::Result<Vec<AccountStatus>> {
        self.status_for_platform(config, None).await
    }

    pub async fn status_for_platform(
        &self,
        config: &AccountsConfig,
        platform: Option<Platform>,
    ) -> anyhow::Result<Vec<AccountStatus>> {
        let pools = self
            .postgres
            .list_accounts(true)
            .await?
            .into_iter()
            .filter(|pool| platform.is_none_or(|platform| pool.platform == platform))
            .collect::<Vec<_>>();
        let mut ids_by_platform: BTreeMap<Platform, Vec<u64>> = BTreeMap::new();
        for pool in &pools {
            ids_by_platform
                .entry(pool.platform)
                .or_default()
                .push(pool.id);
        }
        let mut runtime_by_id = HashMap::new();
        for (platform, ids) in ids_by_platform {
            let runtimes = self
                .load_pool_runtime_snapshots(platform, &ids, &[])
                .await?;
            runtime_by_id.extend(ids.into_iter().zip(runtimes));
        }
        let mut statuses = Vec::with_capacity(pools.len());
        for pool in pools {
            let runtime = runtime_by_id
                .remove(&pool.id)
                .unwrap_or_else(|| Err(anyhow::anyhow!("missing account coordinator snapshot")));
            let Ok(runtime) = runtime else {
                statuses.push(AccountStatus {
                    dispatched_total: self.account_dispatched_total(pool.id),
                    account: pool,
                    in_flight: 0,
                    cooldown_remaining_secs: 0,
                    cooldown_reason: None,
                    transient_failure_streak: 0,
                    transient_failure_ttl_secs: 0,
                    dispatchable: false,
                    skipped_reason: Some("coordinator_state_invalid".to_string()),
                    quality: None,
                });
                continue;
            };
            let in_flight = runtime.in_flight;
            let global_in_flight = runtime.global_in_flight;
            let cooldown_remaining_secs = runtime.pool_cooldown_remaining_secs;
            let cooldown_reason = runtime.pool_cooldown_reason;
            let transient_failure_streak = runtime.transient_failure_streak;
            let transient_failure_ttl_secs = runtime
                .transient_failure_ttl
                .map(|ttl| ttl.as_secs().max(1))
                .unwrap_or(0);
            let skipped_reason = Self::skip_reason(
                &pool,
                in_flight,
                global_in_flight,
                cooldown_remaining_secs,
                config,
            );
            // 主开关关闭时不展示质量数据：此时它既不参与调度，
            // 展示出来只会让运维误以为调度正在依据它决策。
            let quality = config
                .quality_aware_scheduling_enabled
                .then_some(runtime.quality.as_ref())
                .flatten()
                .map(|quality| AccountQualityView::from_state(quality, config, account_now_ms()));
            statuses.push(AccountStatus {
                dispatchable: skipped_reason.is_none(),
                dispatched_total: self.account_dispatched_total(pool.id),
                account: pool,
                in_flight,
                cooldown_remaining_secs,
                cooldown_reason,
                transient_failure_streak,
                transient_failure_ttl_secs,
                skipped_reason,
                quality,
            });
        }
        Ok(statuses)
    }

    /// 模型列表接口在某条路由上应返回的条目；`catalog` 是该平台的模型清单。
    pub async fn route_listed_models(
        &self,
        adapter: &'static dyn crate::platform::PlatformAdapter,
        route: &crate::config::routes::RouteConfig,
        endpoint: &str,
        catalog: &[crate::common::contracts::models::ModelCapabilityItem],
        model_mapping: &crate::config::ModelMappingConfig,
    ) -> Vec<crate::common::contracts::models::CatalogModel> {
        let pools = self
            .load_static_pool_snapshot_for_platform(adapter.platform())
            .await;
        route_listed_models(adapter, route, endpoint, catalog, model_mapping, &pools)
    }

    #[cfg(test)]
    pub async fn has_available_pool(&self, platform: Platform, config: &AccountsConfig) -> bool {
        self.pool_availability_snapshot(platform, &HashSet::new(), config)
            .await
            .available_pools
            > 0
    }

    #[cfg(test)]
    pub async fn has_eligible_pool(&self, platform: Platform, config: &AccountsConfig) -> bool {
        self.has_eligible_pool_matching(platform, config, None, None)
            .await
    }

    #[cfg(test)]
    pub async fn has_eligible_pool_for_model(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        model: &str,
    ) -> bool {
        let model_candidates = normalize_account_support_candidates_for_platform(platform, [model]);
        self.has_eligible_pool_matching(platform, config, Some(&model_candidates), None)
            .await
    }

    pub async fn has_eligible_pool_for_route_and_model(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        endpoint: &str,
        model: &str,
    ) -> bool {
        let model_candidates = normalize_account_support_candidates_for_platform(platform, [model]);
        self.has_eligible_pool_matching(platform, config, Some(&model_candidates), Some(endpoint))
            .await
    }

    pub fn has_cached_eligible_pool_for_route_and_model(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        endpoint: &str,
        model: &str,
    ) -> bool {
        let model_candidates = normalize_account_support_candidates_for_platform(platform, [model]);
        self.has_cached_eligible_pool_matching(
            platform,
            config,
            Some(&model_candidates),
            Some(endpoint),
        )
    }

    #[cfg(test)]
    pub async fn has_immediately_available_pool_for_model(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        model: &str,
        max_wait: Duration,
    ) -> bool {
        let model_candidates = normalize_account_support_candidates_for_platform(platform, [model]);
        self.has_immediately_available_pool_matching(
            platform,
            config,
            Some(&model_candidates),
            None,
            max_wait,
        )
        .await
    }

    pub async fn has_immediately_available_pool_for_route_and_model(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        endpoint: &str,
        model: &str,
        max_wait: Duration,
    ) -> bool {
        let model_candidates = normalize_account_support_candidates_for_platform(platform, [model]);
        self.has_immediately_available_pool_matching(
            platform,
            config,
            Some(&model_candidates),
            Some(endpoint),
            max_wait,
        )
        .await
    }

    #[cfg(test)]
    pub fn has_cached_immediately_available_pool_for_model(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        model: &str,
    ) -> bool {
        let model_candidates = normalize_account_support_candidates_for_platform(platform, [model]);
        self.has_cached_immediately_available_pool_matching(
            platform,
            config,
            Some(&model_candidates),
            None,
        )
    }

    pub fn has_cached_immediately_available_pool_for_route_and_model(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        endpoint: &str,
        model: &str,
    ) -> bool {
        let model_candidates = normalize_account_support_candidates_for_platform(platform, [model]);
        self.has_cached_immediately_available_pool_matching(
            platform,
            config,
            Some(&model_candidates),
            Some(endpoint),
        )
    }
}

fn external_route_known_tool_names(route: &DispatchRequest) -> Arc<Vec<String>> {
    route
        .preparation_cache
        .known_tool_names
        .get_or_init(|| {
            route.preparation_cache.record_known_tool_name_build();
            let names = route
                .request_cache()
                .known_tool_names(&route.ctx.facts, &route.effective_raw_body);
            Arc::new(names)
        })
        .clone()
}

fn estimated_external_request_input_tokens(
    route: &DispatchRequest,
    projection: Option<&ExternalUsageProjectionContext>,
) -> i32 {
    projection
        .map(|projection| projection.raw_input_tokens)
        .filter(|tokens| *tokens > 0)
        .or_else(|| (route.request_input_tokens > 0).then_some(route.request_input_tokens))
        .or_else(|| {
            route
                .request_cache()
                .provided_input_tokens(&route.ctx.facts)
        })
        .or_else(|| {
            let cache = external_route_projection_cache(route)?;
            Some(
                route
                    .ctx
                    .adapter
                    .shaping_inputs()
                    .input_tokens_from_cache(cache.platform_cache.as_ref()),
            )
        })
        .unwrap_or(0)
        .max(0)
}

#[cfg(test)]
use crate::shaping::cost_floor::uplift_tokens;

fn account_billing(
    route: &DispatchRequest,
    pool: &Account,
    request_input_tokens: Option<i32>,
    (raw_usage, raw_cost_usage): (CacheUsage, CacheUsage),
    shaped_usage: CacheUsage,
    reported_usage: CacheUsage,
    usage_projection_applied: bool,
) -> AccountBilling {
    let routing = route.request_cache().routing(&route.ctx.facts);
    let pricing_model = route
        .resolution
        .upstream_model
        .as_deref()
        .or(routing.model_hint)
        .or(routing.provided_model)
        .unwrap_or("unknown");
    crate::billing::account_billing::account_billing_for_platform(
        &route.services.pricing_catalog,
        route.ctx.facts.platform,
        crate::billing::account_billing::BillingInput {
            pricing_model,
            request_input_tokens,
            raw_usage,
            raw_cost_usage,
            shaped_usage,
            reported_usage,
            usage_projection_applied,
            raw_usage_source: pool.raw_usage_source,
            usage_projection_mode: pool.usage_projection_mode.as_str(),
        },
    )
}

fn build_external_usage_projection_context(
    route: &DispatchRequest,
    pool: &Account,
    uplift_percent: u32,
    cost_floor_enabled: bool,
    cost_floor_margin_percent: u32,
    output_uplift_min_tokens: i32,
    output_uplift_percent: u32,
) -> Option<ExternalUsageProjectionContext> {
    usage_projection::build_context(
        route,
        pool,
        uplift_percent,
        cost_floor_enabled,
        cost_floor_margin_percent,
        output_uplift_min_tokens,
        output_uplift_percent,
    )
}

#[cfg(test)]
fn count_external_route_input_tokens(payload: &MessagesRequest) -> i32 {
    crate::platform::claude::tokens::count_request_tokens(
        payload.system.as_deref(),
        &payload.messages,
        payload.tools.as_deref(),
    ) as i32
}

#[cfg(test)]
use crate::config::{
    PrefixToolCachePolicy, PromptCacheCreationControlConfig, PromptCacheSimulationMode,
    ReportedUsageConfig,
};
#[cfg(test)]
use crate::shaping::{ReportedCacheUsagePolicy, tracker::PromptCacheBounds};

#[cfg(test)]
mod terminal_event_tests {
    use super::*;

    fn sse(name: &str, data: &str) -> Bytes {
        Bytes::from(format!("event: {name}\ndata: {data}\n\n"))
    }

    #[test]
    fn message_stop_and_stop_reason_delta_are_terminal() {
        assert!(external_stream_chunk_has_terminal_event(&sse(
            "message_stop",
            r#"{"type":"message_stop"}"#
        )));
        assert!(external_stream_chunk_has_terminal_event(&sse(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":5}}"#
        )));
        assert!(external_stream_chunk_has_terminal_event(
            &Bytes::from_static(b"data: [DONE]\n\n")
        ));
        assert!(external_stream_chunk_has_terminal_event(
            &Bytes::from_static(
                b"data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}]}\n\n"
            )
        ));
    }

    #[test]
    fn content_events_and_null_stop_reason_are_not_terminal() {
        for (name, data) in [
            (
                "message_start",
                r#"{"type":"message_start","message":{"id":"m"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":1}}"#,
            ),
            ("ping", r#"{"type":"ping"}"#),
        ] {
            assert!(
                !external_stream_chunk_has_terminal_event(&sse(name, data)),
                "{name} must not count as terminal"
            );
        }
        assert!(!external_stream_chunk_has_terminal_event(
            &Bytes::from_static(
                b"data: {\"choices\":[{\"finish_reason\":null,\"delta\":{\"content\":\"x\"}}]}\n\n"
            )
        ));
        // 有些 OpenAI 兼容上游每个分片都带空的 finish_reason / stop_reason，不是流结束。
        for chunk in [
            &b"data: {\"choices\":[{\"finish_reason\":\"\",\"delta\":{\"content\":\"x\"}}]}\n\n"[..],
            &b"data: {\"choices\":[{\"finish_reason\":\" \",\"delta\":{\"content\":\"x\"}}]}\n\n"[..],
            &b"data: {\"choices\":[{\"finish_reason\":0,\"delta\":{\"content\":\"x\"}}]}\n\n"[..],
            &b"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"\"}}\n\n"[..],
        ] {
            assert!(
                !external_stream_chunk_has_terminal_event(&Bytes::copy_from_slice(chunk)),
                "{}",
                String::from_utf8_lossy(chunk)
            );
        }
        assert!(external_stream_chunk_has_terminal_event(
            &Bytes::from_static(
                b"data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}]}\n\n"
            )
        ));
    }

    #[test]
    fn terminal_event_is_found_inside_a_multi_event_chunk() {
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&sse(
            "content_block_stop",
            r#"{"type":"content_block_stop","index":0}"#,
        ));
        chunk.extend_from_slice(&sse(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}"#,
        ));
        chunk.extend_from_slice(&sse("message_stop", r#"{"type":"message_stop"}"#));
        assert!(external_stream_chunk_has_terminal_event(&Bytes::from(
            chunk
        )));
        // 不完整的尾事件（没有空行分隔）不算。
        assert!(!external_stream_chunk_has_terminal_event(
            &Bytes::from_static(b"event: message_stop\ndata: {\"type\":\"message_stop\"}")
        ));
    }
}

#[cfg(test)]
#[path = "../shaping/golden_tests.rs"]
mod golden_tests;
#[cfg(test)]
pub(crate) mod tests;

/// 模型列表接口在某条路由上应返回的条目。
///
/// - 平台清单不为空：清单里开了“列出”的条目。
/// - 平台清单为空（该平台不限制模型）：各账号声明能接的名字——白名单账号名单里的名字、
///   账号映射规则的来源名、全局映射规则的来源名。
///
/// 两种情况都按同一条件过滤：路由的模型规则允许这个名字，且至少有一个启用的账号按自己的映射
/// 设置能承接它。
fn route_listed_models(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    route: &crate::config::routes::RouteConfig,
    endpoint: &str,
    catalog: &[crate::common::contracts::models::ModelCapabilityItem],
    model_mapping: &crate::config::ModelMappingConfig,
    pools: &[AccountEligibility],
) -> Vec<crate::common::contracts::models::CatalogModel> {
    let platform = adapter.platform();
    if !route.enabled_for_platform(platform) {
        return Vec::new();
    }
    let serving = pools
        .iter()
        .filter(|pool| {
            pool.platform == platform
                && pool.enabled
                && route.account_rule.allows_account(pool.id)
                && account_eligibility_route_allowed(pool, Some(endpoint))
        })
        .collect::<Vec<_>>();
    let declared;
    let entries = if catalog.is_empty() {
        declared = account_declared_model_entries(platform, &serving, model_mapping);
        declared.as_slice()
    } else {
        catalog
    };
    adapter
        .local_endpoints()
        .listed_models(entries)
        .into_iter()
        .filter(|model| {
            if !crate::models::support::route_model_rule_allows_for_platform(
                platform,
                &route.model_rule,
                &model.id,
            ) {
                return false;
            }
            let requested =
                crate::models::catalog::normalize_model_id_for_platform(platform, &model.id);
            let processed = model_mapping.target_for(&requested).unwrap_or(&requested);
            let candidates = normalize_account_support_candidates_for_platform(
                platform,
                [requested.as_str(), processed],
            );
            serving
                .iter()
                .any(|pool| account_eligibility_matches_supported_models(pool, Some(&candidates)))
        })
        .collect()
}

/// 平台清单为空时的候选名字：账号和全局映射里明确写出来的模型名。内置模型表里有的带上它的
/// 能力信息，其余只有名字。
fn account_declared_model_entries(
    platform: Platform,
    serving: &[&AccountEligibility],
    model_mapping: &crate::config::ModelMappingConfig,
) -> Vec<crate::common::contracts::models::ModelCapabilityItem> {
    use crate::common::contracts::models::{
        ModelCapabilityItem, ModelFilterMode, ModelMappingMode,
    };

    let mut names: Vec<String> = Vec::new();
    let mut declare = |name: &str| {
        let name = crate::models::catalog::normalize_model_id_for_platform(platform, name);
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    };
    for pool in serving {
        if pool.model_filter_mode == ModelFilterMode::Allowlist {
            for model in pool.supported_models.iter() {
                declare(model);
            }
        }
        if pool.model_mapping_mode != ModelMappingMode::Passthrough {
            for rule in pool.model_mapping_rules.iter().filter(|rule| rule.enabled) {
                declare(&rule.source);
            }
        }
    }
    if model_mapping.enabled {
        for rule in model_mapping.rules.iter().filter(|rule| rule.enabled) {
            declare(&rule.source);
        }
    }
    if names.is_empty() {
        return Vec::new();
    }
    let mut builtin =
        crate::models::catalog::ModelCapabilitiesCatalog::seed_status_for_platform(platform)
            .models
            .into_iter()
            .map(|item| (item.model.clone(), item))
            .collect::<HashMap<_, _>>();
    names
        .into_iter()
        .map(|name| match builtin.remove(&name) {
            Some(mut item) => {
                item.listed = true;
                item
            }
            None => ModelCapabilityItem {
                platform,
                listed: true,
                display_name: name.clone(),
                model: name,
                description: None,
                max_input_tokens: None,
                max_output_tokens: None,
                supports_prompt_caching: None,
                supported_input_types: vec!["TEXT".to_string()],
                source: None,
            },
        })
        .collect()
}

mod breaker;
mod capacity;
mod capture;
mod coordination;
mod debug;
mod errors;
mod failover;
mod forward;
mod health;
mod latency;
mod lease;
mod record;
mod selection;
mod snapshot;
mod transport;

#[cfg(test)]
use breaker::ACCOUNT_COORDINATOR_MAX_IN_FLIGHT;
#[cfg(test)]
use breaker::ACCOUNT_SELECTION_MAX_IN_FLIGHT;
use breaker::ACCOUNT_SELECTION_RETRY_AFTER;
use breaker::AccountCoordinatorBreaker;
use breaker::AccountCoordinatorFailureKind;
use breaker::AccountCoordinatorOpen;
use breaker::AccountCoordinatorOpenKind;
use breaker::AccountSelectionBreaker;
use breaker::AccountSelectionFailureKind;
use breaker::AccountSelectionUnavailable;
use capacity::ACCOUNT_QUEUE_REDIS_OPERATION_TIMEOUT;
use capacity::ACCOUNT_QUEUE_REDIS_RETRY_DELAY;
use capacity::AccountQueueGuard;
use capacity::ExternalCapacityDecision;
use capacity::PoolAcquireUnavailable;
use capacity::PoolCapacityWaitContext;
use capacity::PoolCapacityWaitReason;
use capacity::PoolCooldownScope;
use capacity::PoolCoordinatorUnavailableKind;
#[cfg(test)]
use capacity::account_queue_lease_policy;
use capture::ExternalUsageCapture;
use capture::apply_estimated_usage_capture;
use capture::external_usage_capture_output_estimate;
use capture::update_external_usage_capture;
use capture::update_external_usage_capture_output_estimate;
use capture::update_external_usage_capture_request_input;
use capture::update_external_usage_capture_stop_reason;
#[cfg(test)]
use coordination::ACCOUNT_COORDINATION_SCOPE;
use coordination::ACCOUNT_COORDINATOR_RECOVERY_GRACE_SECS;
use coordination::ACCOUNT_COORDINATOR_REDIS_OPERATION_TIMEOUT;
#[cfg(test)]
use coordination::ACCOUNT_COORDINATOR_RUN_ID_PROBE_INTERVAL_SECS;
use coordination::ACCOUNT_LOCAL_MUTATION_DISPATCH_TRUST_TTL;
use debug::ExternalUsageDebugNonStreamRecordContext;
use debug::ExternalUsageDebugStreamCapture;
use debug::ExternalUsageDebugStreamRecordContext;
use debug::ExternalWireDebugCapture;
#[cfg(test)]
use debug::ExternalWireDebugSseCapture;
use debug::ExternalWireDebugStreamSide;
#[cfg(test)]
use debug::account_usage_debug_cache_usage;
use debug::account_usage_debug_non_stream_record;
use debug::account_usage_debug_stream_record;
use debug::account_wire_debug_non_stream_record;
#[cfg(test)]
use debug::account_wire_debug_observe_parsed_event;
#[cfg(test)]
use debug::account_wire_debug_observe_sse_event;
#[cfg(test)]
use debug::account_wire_debug_request_summary;
use debug::account_wire_debug_stream_record;
#[cfg(test)]
use debug::collect_account_usage_debug_candidates;
use debug::record_external_usage_debug_parsed_event;
#[cfg(test)]
use debug::record_external_usage_debug_sse_event;
use debug::record_external_wire_debug_parsed_events;
#[cfg(test)]
use debug::record_external_wire_debug_sse_bytes;
use debug::usage_debug_enabled;
use debug::usage_debug_max_body_bytes;
use debug::wire_debug_enabled;
use debug::wire_debug_max_body_bytes;
#[cfg(test)]
use errors::ACCOUNT_RETRY_AFTER_MAX_SECS;
pub use errors::AccountFinalError;
pub use errors::AccountForwardOutcome;
use errors::EXTERNAL_EARLY_COMMIT_CLIENT_GONE_MESSAGE;
use errors::EXTERNAL_EARLY_COMMIT_CLIENT_GONE_REASON;
use errors::ExternalForwardError;
use errors::ExternalStreamErrorMask;
use errors::UsageErrorDiagnostics;
use errors::account_lease_lost_forward_error;
#[cfg(test)]
use errors::anthropic_error_type_for_external_error;
#[cfg(test)]
use errors::classify_external_error;
#[cfg(test)]
use errors::error_type_for_external_error;
use errors::external_attempt_rejection_final_error;
use errors::external_capacity_error;
use errors::external_capacity_final_error;
use errors::external_early_commit_downstream_gone_error;
use errors::external_error_diagnostics;
use errors::external_error_is_pre_output_stream_failure;
use errors::external_error_record_message;
#[cfg(test)]
use errors::external_final_error_from_error;
use errors::external_pre_output_stream_network_error;
use errors::external_pre_output_stream_protocol_error;
#[cfg(test)]
use errors::external_public_error_from_parts;
use errors::inference_attempt_rejection_reason;
use errors::should_defer_synthetic_capacity_error_to_last_pool_error;
use errors::synthetic_external_capacity_error_diagnostics;
use errors::synthetic_external_error_diagnostics;
use failover::effective_account_pre_output_stream_retry_enabled;
#[cfg(test)]
use failover::external_payload_guard_retry_route;
#[cfg(test)]
use failover::route_prefers_early_commit;
#[cfg(test)]
use failover::should_retry_external_payload_guard;
use forward::ProjectedNonStreamBody;
#[cfg(test)]
use forward::cache_usage_from_any_value;
use forward::estimated_external_usage_from_parts_with_adapter;
#[cfg(test)]
use forward::maybe_project_non_stream_usage;
#[cfg(test)]
use forward::maybe_project_non_stream_usage_with_tools;
#[cfg(test)]
use forward::process_non_stream_response_usage;
#[cfg(test)]
use forward::process_non_stream_response_usage_with_repair;
#[cfg(test)]
use health::ACCOUNT_AUTO_DISABLE_REASONS;
#[cfg(test)]
use health::ACCOUNT_COOLDOWN_REDIS_TIMEOUT;
use health::ACCOUNT_QUALITY_SAMPLE_MAX_TASKS;
use health::ACCOUNT_SUCCESS_RESET_MAX_TASKS;
use health::ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS;
use health::account_cooldown_keys;
use health::account_model_cooldown_key;
use health::account_transient_failure_key;
#[cfg(test)]
use health::account_transient_failure_reason_key;
#[cfg(test)]
use health::auto_disable_reason_enabled;
#[cfg(test)]
use health::external_error_affects_pool_quality;
use health::normalize_account_model_cooldown_key_model;
#[cfg(test)]
use health::pool_auto_disable_policy_enabled;
use health::should_mark_account_hard_cooldown;
use health::should_record_account_soft_failure;
pub use latency::ExternalLatencyTraceState;
use latency::external_usage_latency_trace;
#[cfg(test)]
use lease::ACCOUNT_LEASE_MAX_AGE_SECS;
#[cfg(test)]
use lease::ACCOUNT_RELEASE_BATCH_SIZE;
#[cfg(test)]
use lease::ACCOUNT_RELEASE_CAPACITY;
#[cfg(test)]
use lease::ACCOUNT_RELEASE_FALLBACK_ACCEPTED;
#[cfg(test)]
use lease::ACCOUNT_RELEASE_FALLBACK_FINISHED;
#[cfg(test)]
use lease::ACCOUNT_RELEASE_FALLBACK_MAX_IN_FLIGHT;
#[cfg(test)]
use lease::ACCOUNT_RELEASE_FALLBACK_REJECTED;
use lease::AccountLease;
#[cfg(test)]
use lease::AccountLeaseReleaseKind;
#[cfg(test)]
use lease::AccountLeaseState;
#[cfg(test)]
use lease::AccountPendingRelease;
use lease::AccountReleaseDispatcher;
#[cfg(test)]
use lease::AccountReleaseDispatcherState;
#[cfg(test)]
use lease::AccountReleaseIntent;
#[cfg(test)]
pub(crate) use lease::InFlightObservation;
#[cfg(test)]
use lease::LocalConcurrencyGate;
use lease::PoolAcquireResult;
use lease::PoolDispatchFenceFlight;
use lease::PoolDispatchFenceResult;
use lease::account_lease_lost;
use lease::account_now_ms;
#[cfg(test)]
use lease::account_release_fallback_semaphore;
use lease::deterministic_duration_jitter;
#[cfg(test)]
use lease::local_account_gate_shard;
use lease::release_account_queue_lease_reliably;
#[cfg(test)]
use lease::spawn_external_release_fallback;
#[cfg(test)]
use lease::try_acquire_local_concurrency;
use record::EstimatedExternalUsage;
use record::ExternalStreamUsageRecordContext;
use record::account_billing_from_capture;
#[cfg(test)]
use record::account_billing_from_capture_ref;
#[cfg(test)]
use record::account_billing_from_stream_estimate;
#[cfg(test)]
use record::external_record_usage_source;
#[cfg(test)]
use record::external_standard_usage_for_status;
use selection::AccountCandidate;
use selection::AccountDegradeDecision;
use selection::AccountQualityBaseline;
use selection::account_eligibility_matches_supported_models;
use selection::account_eligibility_route_allowed;
#[cfg(test)]
use selection::account_matches_supported_models;
use selection::account_matches_supported_models_normalized;
use selection::account_route_allowed;
#[cfg(test)]
use selection::evaluate_account_degrade;
use selection::evaluate_account_degrade_relative;
#[cfg(test)]
use selection::median_of;
#[cfg(test)]
use selection::relative_penalty;
use selection::route_account_allowed;
#[cfg(test)]
use selection::select_account_candidate;
use snapshot::ACCOUNT_AUTHORITATIVE_SNAPSHOT_WAIT_TIMEOUT;
#[cfg(test)]
use snapshot::ACCOUNT_AVAILABILITY_CACHE_TTL;
#[cfg(test)]
use snapshot::ACCOUNT_SELECTION_RUNTIME_SNAPSHOT_TTL;
use snapshot::ACCOUNT_STATIC_SNAPSHOT_FAILURE_RETRY;
use snapshot::ACCOUNT_STATIC_SNAPSHOT_FRESH_TTL;
use snapshot::ACCOUNT_STATIC_SNAPSHOT_REFRESH_TIMEOUT;
use snapshot::ACCOUNT_STATIC_SNAPSHOT_STALE_TTL;
use snapshot::CachedAuthoritativePoolSnapshot;
#[cfg(test)]
use snapshot::CachedPoolAvailabilitySnapshot;
use snapshot::CachedSelectionRuntimeSnapshot;
use snapshot::CachedStaticPoolSnapshot;
use snapshot::PoolAvailabilitySnapshot;
use snapshot::PoolRuntimeSnapshot;
use snapshot::PoolSelectionSnapshot;
use snapshot::SelectionRuntimeSnapshotKey;
use snapshot::materialize_selection_runtime_snapshots;
use snapshot::selection_unavailable_snapshot;
use transport::ACCOUNT_ERROR_RESPONSE_MAX_BYTES;
use transport::ACCOUNT_NON_STREAM_RESPONSE_MAX_BYTES;
use transport::DEFAULT_ACCOUNT_REQUEST_TIMEOUT_SECS;
use transport::ExternalForwardResponse;
use transport::PreparedExternalForwardRequest;
#[cfg(test)]
use transport::TestDispatchAfterPrepareGate;
#[cfg(test)]
use transport::account_models_url;
#[cfg(test)]
use transport::account_outbound_body;
#[cfg(test)]
use transport::account_prepare_request;
#[cfg(test)]
use transport::account_probe_headers;
use transport::account_reqwest_client;
#[cfg(test)]
use transport::account_url;
pub(crate) use transport::apply_account_header_overrides;
use transport::apply_forwarded_response_headers;
use transport::disable_proxy_buffering_for_stream_response;
use transport::external_dispatch_deadline;
use transport::external_protocol_contamination_error;
#[cfg(test)]
use transport::external_request_send_timeout;
use transport::external_response_body_read_error;
#[cfg(test)]
use transport::forward_headers;
#[cfg(test)]
pub use transport::normalize_account_model_mapping_rules;
#[cfg(test)]
pub(crate) use transport::passthrough_test_prepare;
use transport::response_headers_look_like_sse;
use transport::sanitized_external_network_error;
use transport::success_error_body_protocol_error;
use transport::success_protocol_error;
use transport::success_response_headers_look_like_html;
#[cfg(test)]
use transport::success_response_looks_like_error_body;
use transport::success_response_looks_like_html;

#[cfg(test)]
use crate::{
    billing::catalog::PricingCatalog,
    common::inference_attempt_budget::InferenceAttemptBudget,
    models::catalog::ModelCapabilitiesCatalog,
    shaping::{creation_control::PromptCacheCreationController, tracker::PromptCacheTracker},
};

mod stream_output;
mod stream_runtime;

#[cfg(test)]
use stream_runtime::ACCOUNT_MAX_SSE_EVENT_BUFFER_BYTES;
use stream_runtime::ExternalAnthropicTranscriptState;
use stream_runtime::ExternalStreamProcessingPlan;
use stream_runtime::SAFE_EXTERNAL_STREAM_ERROR_EVENT;
use stream_runtime::account_stream_idle_deadline;
use stream_runtime::account_stream_keepalive_deadline;
use stream_runtime::account_stream_keepalive_interval;
use stream_runtime::capture_external_transcript_fatal_error;
#[cfg(test)]
use stream_runtime::capture_sse_event_usage;
#[cfg(test)]
use stream_runtime::count_external_stream_events_before_first_output;
use stream_runtime::drain_sse_batch_with_scanner;
#[cfg(test)]
use stream_runtime::drain_sse_events;
#[cfg(test)]
use stream_runtime::drain_sse_events_with_transcript;
use stream_runtime::effective_account_stream_response_mode;
#[cfg(test)]
use stream_runtime::estimate_external_stream_output_tokens;
#[cfg(test)]
use stream_runtime::external_post_output_terminal_error_event;
use stream_runtime::external_post_output_terminal_error_event_with_adapter;
#[cfg(test)]
use stream_runtime::external_sse_event_commits_pre_output_stream;
#[cfg(test)]
use stream_runtime::external_stream_chunk_has_first_output;
#[cfg(test)]
use stream_runtime::external_stream_chunk_has_terminal_event;
use stream_runtime::find_sse_event_delimiter;
#[cfg(test)]
use stream_runtime::finish_external_transcript_state;
use stream_runtime::pre_read_external_stream_before_commit;
#[cfg(test)]
use stream_runtime::process_external_transcript_state;
use stream_runtime::process_parsed_sse_event_with_plan_and_transcript;
#[cfg(test)]
use stream_runtime::process_sse_event_with_plan;
#[cfg(test)]
use stream_runtime::process_sse_event_with_plan_and_transcript;
#[cfg(test)]
use stream_runtime::process_usage_slots_in_sse_value;
#[cfg(test)]
use stream_runtime::project_usage_value;
use stream_runtime::project_usage_value_with_adapter;
use stream_runtime::publish_known_stream_event;
use stream_runtime::record_external_upstream_chunk;
#[cfg(test)]
use stream_runtime::rewrite_sse_event_usage;
use stream_runtime::summarize_stream_batch_with_adapter;
#[cfg(test)]
use stream_runtime::usage_codec;

#[cfg(test)]
#[path = "gemini_fixture_replay_tests.rs"]
mod gemini_fixture_replay_tests;
