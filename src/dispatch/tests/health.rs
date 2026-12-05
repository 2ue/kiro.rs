use super::*;

#[derive(Clone)]
struct FlakyExternalMessagesFakeState {
    hits: Arc<AtomicU64>,
    remaining_failures: Arc<AtomicU64>,
    failure_status: StatusCode,
    failure_body: serde_json::Value,
    success_body: serde_json::Value,
}

struct FlakyExternalMessagesFakeServer {
    base_url: String,
    hits: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl FlakyExternalMessagesFakeServer {
    async fn start_failures_then_success(
        failure_count: u64,
        failure_status: StatusCode,
        failure_body: serde_json::Value,
        success_body: serde_json::Value,
    ) -> Self {
        async fn messages(
            axum::extract::State(state): axum::extract::State<FlakyExternalMessagesFakeState>,
        ) -> impl axum::response::IntoResponse {
            state.hits.fetch_add(1, Ordering::Relaxed);
            let previous = state.remaining_failures.fetch_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |current| (current > 0).then(|| current - 1),
            );
            if previous.is_ok() {
                (state.failure_status, axum::Json(state.failure_body.clone()))
            } else {
                (StatusCode::OK, axum::Json(state.success_body.clone()))
            }
        }

        let hits = Arc::new(AtomicU64::new(0));
        let state = FlakyExternalMessagesFakeState {
            hits: hits.clone(),
            remaining_failures: Arc::new(AtomicU64::new(failure_count)),
            failure_status,
            failure_body,
            success_body,
        };
        let app = axum::Router::new()
            .route("/v1/messages", axum::routing::post(messages))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind flaky external messages fake server");
        let address = listener
            .local_addr()
            .expect("flaky external messages address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve flaky external messages fake server");
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            task,
        }
    }

    fn snapshot(&self) -> u64 {
        self.hits.load(Ordering::Acquire)
    }
}

impl Drop for FlakyExternalMessagesFakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct TurbulentExternalMessagesFakeState {
    hits: Arc<AtomicU64>,
    failures: Arc<AtomicU64>,
    fail_until_hit: u64,
    fail_percent: u8,
    seed: u64,
    statuses: Arc<Vec<(StatusCode, String)>>,
    success_body: serde_json::Value,
}

struct TurbulentExternalMessagesFakeServer {
    base_url: String,
    hits: Arc<AtomicU64>,
    failures: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl TurbulentExternalMessagesFakeServer {
    async fn start(
        fail_until_hit: u64,
        fail_percent: u8,
        seed: u64,
        statuses: Vec<(StatusCode, &str)>,
        success_body: serde_json::Value,
    ) -> Self {
        assert!(!statuses.is_empty(), "turbulent statuses must not be empty");
        async fn messages(
            axum::extract::State(state): axum::extract::State<TurbulentExternalMessagesFakeState>,
        ) -> impl axum::response::IntoResponse {
            let hit = state.hits.fetch_add(1, Ordering::Relaxed) + 1;
            let should_fail = hit <= state.fail_until_hit
                && deterministic_failure_percent(hit, state.seed) < state.fail_percent as u64;
            if should_fail {
                state.failures.fetch_add(1, Ordering::Relaxed);
                let index = deterministic_failure_percent(hit, state.seed ^ 0x51d7_34a3) as usize
                    % state.statuses.len();
                let (status, message) = &state.statuses[index];
                return (*status, axum::Json(fake_external_error_body(message)));
            }
            (StatusCode::OK, axum::Json(state.success_body.clone()))
        }

        let hits = Arc::new(AtomicU64::new(0));
        let failures = Arc::new(AtomicU64::new(0));
        let state = TurbulentExternalMessagesFakeState {
            hits: hits.clone(),
            failures: failures.clone(),
            fail_until_hit,
            fail_percent: fail_percent.min(100),
            seed,
            statuses: Arc::new(
                statuses
                    .into_iter()
                    .map(|(status, message)| (status, message.to_string()))
                    .collect(),
            ),
            success_body,
        };
        let app = axum::Router::new()
            .route("/v1/messages", axum::routing::post(messages))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind turbulent external messages fake server");
        let address = listener
            .local_addr()
            .expect("turbulent external messages address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve turbulent external messages fake server");
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            failures,
            task,
        }
    }

    fn snapshot(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Acquire),
            self.failures.load(Ordering::Acquire),
        )
    }
}

impl Drop for TurbulentExternalMessagesFakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
enum PatternExternalMessagesBehavior {
    AlwaysSuccess,
    AlwaysFail {
        status: StatusCode,
        message: String,
    },
    FailFirst {
        count: u64,
        status: StatusCode,
        message: String,
    },
    Intermittent {
        fail_percent: u8,
        seed: u64,
        statuses: Arc<Vec<(StatusCode, String)>>,
    },
    /// 成功但慢：响应前固定延迟，用于制造"首字慢 / 总耗时长"的质量信号。
    ///
    /// 非流式响应下首字与总耗时是同一个时间点，因此一个延迟参数即可覆盖
    /// D2 的两种慢信号；两者在评分中走不同的归一化项，已由通路 A 单测分别覆盖。
    SlowSuccess {
        delay: Duration,
    },
}

#[derive(Clone)]
struct PatternExternalMessagesFakeState {
    hits: Arc<AtomicU64>,
    failures: Arc<AtomicU64>,
    behavior: PatternExternalMessagesBehavior,
    success_body: serde_json::Value,
}

struct PatternExternalMessagesFakeServer {
    base_url: String,
    hits: Arc<AtomicU64>,
    failures: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl PatternExternalMessagesFakeServer {
    async fn start(
        behavior: PatternExternalMessagesBehavior,
        success_body: serde_json::Value,
    ) -> Self {
        async fn messages(
            axum::extract::State(state): axum::extract::State<PatternExternalMessagesFakeState>,
        ) -> impl axum::response::IntoResponse {
            let hit = state.hits.fetch_add(1, Ordering::Relaxed) + 1;
            let failure = match &state.behavior {
                PatternExternalMessagesBehavior::AlwaysSuccess => None,
                PatternExternalMessagesBehavior::AlwaysFail { status, message } => {
                    Some((*status, message.as_str()))
                }
                PatternExternalMessagesBehavior::FailFirst {
                    count,
                    status,
                    message,
                } if hit <= *count => Some((*status, message.as_str())),
                PatternExternalMessagesBehavior::FailFirst { .. } => None,
                PatternExternalMessagesBehavior::Intermittent {
                    fail_percent,
                    seed,
                    statuses,
                } if deterministic_failure_percent(hit, *seed)
                    < (*fail_percent).min(100) as u64 =>
                {
                    let index = deterministic_failure_percent(hit, *seed ^ 0x0ddc_0ffe) as usize
                        % statuses.len();
                    let (status, message) = &statuses[index];
                    Some((*status, message.as_str()))
                }
                PatternExternalMessagesBehavior::Intermittent { .. } => None,
                PatternExternalMessagesBehavior::SlowSuccess { delay } => {
                    tokio::time::sleep(*delay).await;
                    None
                }
            };
            if let Some((status, message)) = failure {
                state.failures.fetch_add(1, Ordering::Relaxed);
                return (status, axum::Json(fake_external_error_body(message)));
            }
            (StatusCode::OK, axum::Json(state.success_body.clone()))
        }

        let hits = Arc::new(AtomicU64::new(0));
        let failures = Arc::new(AtomicU64::new(0));
        let state = PatternExternalMessagesFakeState {
            hits: hits.clone(),
            failures: failures.clone(),
            behavior,
            success_body,
        };
        let app = axum::Router::new()
            .route("/v1/messages", axum::routing::post(messages))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind pattern external messages fake server");
        let address = listener
            .local_addr()
            .expect("pattern external messages address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve pattern external messages fake server");
        });
        Self {
            base_url: format!("http://{address}"),
            hits,
            failures,
            task,
        }
    }

    async fn always_success(text: &str) -> Self {
        Self::start(
            PatternExternalMessagesBehavior::AlwaysSuccess,
            fake_external_success_body(text),
        )
        .await
    }

    /// 成功但慢的上游：用于制造首字/耗时劣化的质量信号。
    async fn slow_success(delay: Duration, text: &str) -> Self {
        Self::start(
            PatternExternalMessagesBehavior::SlowSuccess { delay },
            fake_external_success_body(text),
        )
        .await
    }

    async fn always_fail(status: StatusCode, message: &str) -> Self {
        Self::start(
            PatternExternalMessagesBehavior::AlwaysFail {
                status,
                message: message.to_string(),
            },
            fake_external_success_body("unused"),
        )
        .await
    }

    async fn fail_first(count: u64, status: StatusCode, message: &str, success_text: &str) -> Self {
        Self::start(
            PatternExternalMessagesBehavior::FailFirst {
                count,
                status,
                message: message.to_string(),
            },
            fake_external_success_body(success_text),
        )
        .await
    }

    async fn intermittent(
        fail_percent: u8,
        seed: u64,
        statuses: Vec<(StatusCode, &str)>,
        success_text: &str,
    ) -> Self {
        Self::start(
            PatternExternalMessagesBehavior::Intermittent {
                fail_percent,
                seed,
                statuses: Arc::new(
                    statuses
                        .into_iter()
                        .map(|(status, message)| (status, message.to_string()))
                        .collect(),
                ),
            },
            fake_external_success_body(success_text),
        )
        .await
    }

    fn snapshot(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Acquire),
            self.failures.load(Ordering::Acquire),
        )
    }
}

impl Drop for PatternExternalMessagesFakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn deterministic_failure_percent(index: u64, seed: u64) -> u64 {
    let mut mixed = index.wrapping_add(seed).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    mixed ^= mixed >> 33;
    mixed = mixed.wrapping_mul(0xff51_afd7_ed55_8ccd);
    mixed ^= mixed >> 33;
    mixed % 100
}

async fn create_messages_pool_with_concurrency(
    postgres: &PostgresStore,
    name: &str,
    priority: i32,
    base_url: &str,
    max_concurrent_requests: u32,
) -> Account {
    let mut request = create_pool_request(name, priority, true);
    request.base_url = base_url.to_string();
    request.max_concurrent_requests = max_concurrent_requests;
    request.supported_models = vec!["claude-sonnet-4-6".to_string()];
    postgres.create_account(request).await.unwrap()
}

// ---- 账号被动质量采样：错误归因单元测试 ----

fn quality_test_error(
    status: Option<StatusCode>,
    message: &str,
    cooldown_reason: Option<&str>,
) -> AccountError {
    AccountError {
        status,
        message: message.to_string(),
        retryable: true,
        auto_disable_reason: None,
        cooldown: cooldown_reason.map(|reason| (Duration::from_secs(10), reason.to_string())),
        protocol_error: None,
        raw_upstream_error: None,
    }
}

/// 构造一个带质量数据的调度候选。
fn quality_candidate(
    pool: Account,
    in_flight: u32,
    transient_failure_streak: u32,
    quality: AccountQualityState,
) -> AccountCandidate {
    AccountCandidate {
        pool,
        in_flight,
        transient_failure_streak,
        quality: Some(quality),
    }
}

// ============================================================================
// P0-b 质量感知选择：单元测试 + 通路 A 高并发分布测试
// 测试维度设计见 docs/plantree/.../quality-aware-scheduling-test-matrix.md
// ============================================================================

/// 构造带指定质量信号的池候选。
fn scored_pool(
    id: u64,
    priority: i32,
    error_rate: f64,
    ttft_ms: Option<f64>,
    latency_ms: Option<f64>,
) -> AccountCandidate {
    let mut pool = test_pool(&format!("https://pool-{id}.example.test"), true);
    pool.id = id;
    pool.priority = priority;
    pool.max_concurrent_requests = 64;
    quality_candidate(
        pool,
        0,
        0,
        AccountQualityState {
            recent_error_rate: error_rate,
            ttft_ewma_ms: ttft_ms,
            latency_ewma_ms: latency_ms,
            sample_count: 100,
            ..Default::default()
        },
    )
}

/// 跑 N 次选择，返回每个池的命中份额。
///
/// 选择函数用未播种的 `fastrand` 做打散，因此只能做统计断言。
/// 样本量取 4000 以保证份额断言稳定。
fn selection_shares(
    candidates: &[AccountCandidate],
    config: &AccountsConfig,
    now_ms: i64,
    rounds: usize,
) -> HashMap<u64, f64> {
    let mut counts: HashMap<u64, u64> = HashMap::new();
    for _ in 0..rounds {
        let selected = select_account_candidate(candidates.to_vec(), config, now_ms)
            .expect("候选集非空时必须能选出一个池");
        *counts.entry(selected.id).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(id, count)| (id, count as f64 / rounds as f64))
        .collect()
}

const DISTRIBUTION_ROUNDS: usize = 4_000;

fn quality_enabled_config() -> AccountsConfig {
    AccountsConfig {
        quality_aware_scheduling_enabled: true,
        ..AccountsConfig::default()
    }
}

// ---- L2-14：主开关关闭等价性（防回归总闸门，必须最先通过）----

// ---- 优先级硬分层（P0-b 修正的核心不变量）----

// ---- 失败率优先级高于延迟曲线（用户明确要求）----

// ---- 可用性底线：降级时保证可用 ----

// ---- 冷启动 / 样本不足 ----

// ---- Top-K 边界 ----

// ---- 相对中位数归一化的数学性质 ----

// ============================================================================
// P1 劣化判定 / 指数退避 / 探测流量 / 恢复爬坡：单元测试
// 对应测试矩阵 D3（时间与恢复轨迹）
// ============================================================================

/// 构造一个已累积足够样本的质量状态。
fn degrade_state(error_rate: f64, probation_level: u32) -> AccountQualityState {
    AccountQualityState {
        recent_error_rate: error_rate,
        sample_count: 100,
        probation_level,
        ..Default::default()
    }
}

// ---- 探测流量：避让不是真冷却 ----

/// 构造一个处于避让期的池候选。
fn probationary_pool(id: u64, priority: i32, until_ms: i64) -> AccountCandidate {
    let mut candidate = scored_pool(id, priority, 0.9, Some(5_000.0), Some(20_000.0));
    if let Some(quality) = candidate.quality.as_mut() {
        quality.probation_until_ms = Some(until_ms);
        quality.probation_level = 1;
        quality.probation_cleared_at_ms = Some(until_ms);
    }
    candidate
}

// ---- 恢复爬坡 ----

// ---- 可观测性视图 ----

// ============================================================================
// L2 真实调度测试：mock 账号 + 高并发
//
// 与通路 A（纯函数单测）的分工：通路 A 验证评分数学，这里验证**整条调度链路**
// ——真实 Postgres + Redis、真实 HTTP mock 上游、真实并发下的流量分布。
// 维度设计见 docs/plantree/.../quality-aware-scheduling-test-matrix.md
//
// 三条防 flaky 纪律（矩阵 §2 调研结论）：
// 1. 质量采样是 fire-and-forget 的 detached task，wave 跑完样本未必已落 Redis
//    → 一律用 wait_for_quality_samples 轮询收敛，不用固定 sleep。
// 2. Top-K 加权随机用未播种的 fastrand → 只断言统计份额区间，不断言精确落点。
// 3. 失败注入用 deterministic_failure_percent，不用 fastrand，保证可复现。
// ============================================================================

/// L2 测试的并发量级。
///
/// 用户明确要求："调度测试不是只搞 1 并发几并发这种，这种测试没有意义"。
/// 256 足以让 Top-K 加权随机的份额收敛到可断言的区间，
/// 也足以暴露羊群效应与并发下的状态竞争。
const L2_WAVE_SIZE: usize = 256;

/// 轮询等待若干池的质量样本落到 Redis。
///
/// **不能用固定 sleep**：质量采样是 detached `tokio::spawn`，wave 返回时
/// 样本可能还在路上。既有测试里的 `sleep(150ms)` 正是 flaky 来源。
async fn wait_for_quality_samples(
    manager: &DispatchManager,
    pool_ids: &[u64],
    min_samples: u64,
) -> bool {
    for _ in 0..100 {
        let mut all_ready = true;
        for pool_id in pool_ids {
            let ready = manager
                .load_pool_runtime_snapshot(*pool_id, &[])
                .await
                .ok()
                .and_then(|runtime| runtime.quality)
                .is_some_and(|quality| quality.sample_count >= min_samples);
            if !ready {
                all_ready = false;
                break;
            }
        }
        if all_ready {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// 读取一个池当前的质量状态。
async fn pool_quality(manager: &DispatchManager, pool_id: u64) -> Option<AccountQualityState> {
    manager
        .load_pool_runtime_snapshot(pool_id, &[])
        .await
        .ok()
        .and_then(|runtime| runtime.quality)
}

/// 跑一轮并发流量，返回全部结果。
async fn run_quality_wave(
    manager: &DispatchManager,
    config: &AccountsConfig,
    batch: &str,
    size: usize,
) -> Vec<AccountForwardOutcome> {
    let batch = batch.to_string();
    futures::future::join_all((0..size).map(|index| {
        let manager = manager.clone();
        let config = config.clone();
        let batch = batch.clone();
        async move {
            let mut route = test_route("claude-sonnet-4-6");
            route.ctx.request_id = format!("req_{batch}_{index}");
            route.ctx.error_id = format!("err_{batch}_{index}");
            replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(5)));
            timeout(
                Duration::from_secs(20),
                manager.forward_with_failover_result(config, route),
            )
            .await
            .expect("质量调度 wave 请求必须在超时前结束")
        }
    }))
    .await
}

/// 统计一轮 wave 中成功的请求数。
fn count_successes(outcomes: &[AccountForwardOutcome]) -> usize {
    outcomes
        .iter()
        .filter(|outcome| match outcome {
            AccountForwardOutcome::Response(response) => response.status() == StatusCode::OK,
            AccountForwardOutcome::FinalError(_) => false,
        })
        .count()
}

/// L2 测试用的基础配置：关闭重试以免掩盖调度分布，保留质量感知。
fn l2_quality_config() -> AccountsConfig {
    AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 1024,
        // 重试会把"选错池"悄悄修正成成功，从而掩盖调度分布问题。
        // L2 要观测的是**第一次选了谁**，所以关掉重试。
        retry_max_attempts: 0,
        same_pool_retry_count: 0,
        quality_aware_scheduling_enabled: true,
        quality_min_samples: 3,
        ..AccountsConfig::default()
    }
}

// ---- L2-14：主开关关闭等价性（防回归总闸门，必须最先通过）----

// ---- L2-01：同优先级内按质量分流 ----

// ---- L2-06 / L2-07：可用性底线（"降级时保证可用"）----

// ---- L2-03 / L2-15：优先级硬分层在真实并发下不被质量分打穿 ----

// ---- L2-10 / L2-11：降级 → 探测 → 恢复的完整时间轨迹 ----

/// 恢复轨迹测试里 mock 上游的失败预算。
///
/// 取 64（约 L2_WAVE_SIZE 的 1/4）：足以把失败率 EWMA 推过降级阈值，
/// 又能确保在阶段一之内耗尽，让探测期与恢复期观测到的是真正"已恢复"的上游。
const FLAKY_FAILURE_BUDGET: u64 = 64;

async fn unused_loopback_base_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind unused loopback port");
    let address = listener.local_addr().expect("unused loopback address");
    drop(listener);
    format!("http://{address}")
}

/// A TCP relay to the real test Redis that can be told to stop forwarding. The redis client
/// completes its connection handshake through the relay; once `stalled` is set every command
/// hangs, which is what a Redis that stopped answering looks like to the account manager.
async fn spawn_stalling_redis_relay(
    upstream: String,
) -> (String, Arc<std::sync::atomic::AtomicBool>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let stalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let relay_stalled = stalled.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut server) = tokio::net::TcpStream::connect(&upstream).await else {
                return;
            };
            let stalled = relay_stalled.clone();
            tokio::spawn(async move {
                let (mut client_read, mut client_write) = client.split();
                let (mut server_read, mut server_write) = server.split();
                let mut client_buf = [0u8; 8192];
                let mut server_buf = [0u8; 8192];
                loop {
                    tokio::select! {
                        read = client_read.read(&mut client_buf) => {
                            let Ok(n) = read else { return };
                            if n == 0 { return }
                            if stalled.load(Ordering::Relaxed) {
                                // Swallow the command: no reply ever comes back.
                                std::future::pending::<()>().await;
                            }
                            if server_write.write_all(&client_buf[..n]).await.is_err() { return }
                        }
                        read = server_read.read(&mut server_buf) => {
                            let Ok(n) = read else { return };
                            if n == 0 { return }
                            if client_write.write_all(&server_buf[..n]).await.is_err() { return }
                        }
                    }
                }
            });
        }
    });
    (format!("redis://{address}/0"), stalled)
}

#[test]
fn all_probationary_pools_still_share_traffic_fairly() {
    // 全员避让（上游整体故障）：候选集不得被清空，且不得退化成只打一个池。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        probe_share_percent: 10,
        ..Default::default()
    };

    let candidates = vec![
        probationary_pool(1, 1, 10_000),
        probationary_pool(2, 1, 10_000),
        probationary_pool(3, 1, 10_000),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    for id in [1u64, 2, 3] {
        let share = shares.get(&id).copied().unwrap_or(0.0);
        assert!(
            share > 0.15,
            "全员避让时池 {id} 仍须获得流量，实际 {share:.3}"
        );
    }
}

#[test]
fn degrade_backoff_doubles_and_is_capped() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        degrade_probation_secs: 100,
        max_probation_secs: 700,
        ..Default::default()
    };

    let secs_at = |level: u32| -> i64 {
        match evaluate_account_degrade(&degrade_state(1.0, level), &config, 0) {
            AccountDegradeDecision::Probation { until_ms, .. } => until_ms / 1_000,
            other => panic!("期望降级，实际 {other:?}"),
        }
    };

    // 第 n 次避让：base * 2^(n-1)，被上限封顶
    assert_eq!(secs_at(0), 100);
    assert_eq!(secs_at(1), 200);
    assert_eq!(secs_at(2), 400);
    assert_eq!(secs_at(3), 700, "超过上限必须被封顶");
    assert_eq!(secs_at(20), 700, "高层级不得溢出，必须稳定在上限");
}

#[test]
fn degrade_does_not_extend_an_active_probation() {
    // 避让期内持续失败不得无限续期，否则池永远等不到恢复爬坡窗口。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        ..AccountsConfig::default()
    };
    let state = AccountQualityState {
        recent_error_rate: 1.0,
        sample_count: 100,
        probation_until_ms: Some(10_000),
        probation_level: 1,
        ..Default::default()
    };
    assert_eq!(
        evaluate_account_degrade(&state, &config, 5_000),
        AccountDegradeDecision::Keep
    );
    // 到期之后才允许再次降级
    assert!(matches!(
        evaluate_account_degrade(&state, &config, 10_001),
        AccountDegradeDecision::Probation { level: 2, .. }
    ));
}

#[test]
fn degrade_ignores_pools_with_insufficient_samples() {
    // 冷启动：前几个请求全失败也不足以定性一个池。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        ..AccountsConfig::default()
    };
    let state = AccountQualityState {
        recent_error_rate: 1.0,
        sample_count: config.quality_min_samples - 1,
        ..Default::default()
    };
    assert_eq!(
        evaluate_account_degrade(&state, &config, 0),
        AccountDegradeDecision::Keep
    );
}

#[test]
fn degrade_level_increments_from_existing_level() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        ..AccountsConfig::default()
    };
    for existing in [0u32, 1, 5] {
        match evaluate_account_degrade(&degrade_state(1.0, existing), &config, 0) {
            AccountDegradeDecision::Probation { level, .. } => {
                assert_eq!(level, existing + 1, "避让层级必须在既有层级上递增");
            }
            other => panic!("期望降级，实际 {other:?}"),
        }
    }
}

#[test]
fn degrade_level_resets_after_recovery_ramp() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        recovery_ramp_secs: 60,
        ..Default::default()
    };
    let state = AccountQualityState {
        recent_error_rate: 1.0,
        sample_count: 100,
        probation_level: 4,
        probation_cleared_at_ms: Some(100_000),
        ..Default::default()
    };

    // 恢复爬坡完成后再次劣化应从第一层开始，即使质量键尚未因持续流量过期。
    match evaluate_account_degrade(&state, &config, 160_000) {
        AccountDegradeDecision::Probation { level, .. } => {
            assert_eq!(level, 1);
        }
        other => panic!("恢复后再次劣化应从第一层开始，实际 {other:?}"),
    }
}

#[test]
fn degrade_never_fires_when_master_switch_is_off() {
    // 主开关关闭时不得写入任何避让状态，否则关开关也无法回退。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: false,
        ..Default::default()
    };
    assert_eq!(
        evaluate_account_degrade(&degrade_state(1.0, 0), &config, 0),
        AccountDegradeDecision::Keep
    );
}

#[test]
fn degrade_requires_error_rate_at_or_above_threshold() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        ..AccountsConfig::default()
    };
    let threshold = config.degrade_error_rate_threshold;

    // 阈值以下不降级
    assert_eq!(
        evaluate_account_degrade(&degrade_state(threshold - 0.01, 0), &config, 0),
        AccountDegradeDecision::Keep
    );
    // 恰好等于阈值即降级（闭区间，避免阈值设 1.0 时永不触发）
    assert!(matches!(
        evaluate_account_degrade(&degrade_state(threshold, 0), &config, 0),
        AccountDegradeDecision::Probation { .. }
    ));
}

#[test]
fn degrade_ttl_covers_probation_window_plus_recovery_ramp() {
    // TTL 若短于避让窗口，避让状态会随 Redis 键过期被抹掉，降级形同虚设。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        degrade_probation_secs: 300,
        max_probation_secs: 300,
        recovery_ramp_secs: 60,
        quality_sample_ttl_secs: 10,
        ..Default::default()
    };

    match evaluate_account_degrade(&degrade_state(1.0, 0), &config, 0) {
        AccountDegradeDecision::Probation {
            until_ms, ttl_secs, ..
        } => {
            assert_eq!(until_ms, 300_000);
            assert!(
                ttl_secs >= 300 + 60,
                "TTL {ttl_secs} 必须覆盖避让窗口加恢复爬坡"
            );
        }
        other => panic!("期望降级，实际 {other:?}"),
    }
}

#[test]
fn degrade_uses_the_current_window_failure_rate() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        quality_min_samples: 5,
        degrade_error_rate_threshold: 0.5,
        ..Default::default()
    };

    // 历史 EWMA 很高，但当前窗口已经恢复：不能因为旧失败率再次触发避让。
    let recovered_window = AccountQualityState {
        recent_error_rate: 0.95,
        sample_count: 100,
        degrade_window_sample_count: 10,
        degrade_window_failure_count: 2,
        ..Default::default()
    };
    assert_eq!(
        evaluate_account_degrade(&recovered_window, &config, 0),
        AccountDegradeDecision::Keep
    );

    // 当前窗口达到阈值时，即使历史 EWMA 较低，也必须触发避让。
    let failing_window = AccountQualityState {
        recent_error_rate: 0.05,
        sample_count: 100,
        degrade_window_sample_count: 10,
        degrade_window_failure_count: 8,
        ..Default::default()
    };
    assert!(matches!(
        evaluate_account_degrade(&failing_window, &config, 0),
        AccountDegradeDecision::Probation { .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_auto_disable_two_managers_claim_one_revision_transition_per_burst() {
    let Some((manager_a, postgres)) = test_account_manager().await else {
        return;
    };
    let manager_b = DispatchManager::new(postgres.clone(), manager_a.redis.clone());
    let config = AccountsConfig {
        enabled: true,
        auto_disable_enabled: true,
        auto_disable_on_auth_error: true,
        auto_disable_failure_threshold: 3,
        auto_disable_window_secs: 60,
        auto_disable_duration_secs: 60,
        ..AccountsConfig::default()
    };
    let mut pool = postgres
        .create_account(create_pool_request("auto-disable-two-manager", 1, true))
        .await
        .unwrap();

    for round in 0..3 {
        let revision_before = pool.revision;
        futures::future::join_all((0..128).map(|index| {
            let manager = if index % 2 == 0 {
                manager_a.clone()
            } else {
                manager_b.clone()
            };
            let config = config.clone();
            let pool = pool.clone();
            async move {
                manager
                    .auto_disable_pool_if_configured(
                        &pool,
                        &config,
                        "auth_error",
                        "test authentication failure",
                    )
                    .await;
            }
        }))
        .await;
        let disabled = postgres
            .get_account(pool.id, true)
            .await
            .unwrap()
            .expect("pool remains present");
        assert!(disabled.auto_disabled, "round {round}");
        assert_eq!(
            disabled.revision,
            revision_before + 1,
            "round {round}: distributed claim and PG CAS permit one transition"
        );
        pool = postgres
            .clear_account_auto_disabled(pool.id)
            .await
            .unwrap()
            .expect("pool remains present");
        assert_eq!(pool.revision, disabled.revision + 1);
    }
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_one_wave_all_pools_transient_502_does_not_blackout_recovery() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool_a_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
        1,
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
        fake_external_success_body("pool-a-recovered"),
    )
    .await;
    let pool_b_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
        1,
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
        fake_external_success_body("pool-b-recovered"),
    )
    .await;
    let pool_c_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
        1,
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
        fake_external_success_body("pool-c-recovered"),
    )
    .await;
    let pool_a = create_messages_pool_with_concurrency(
        &postgres,
        "one-wave-primary",
        1,
        &pool_a_server.base_url,
        64,
    )
    .await;
    let pool_b = create_messages_pool_with_concurrency(
        &postgres,
        "one-wave-secondary",
        10,
        &pool_b_server.base_url,
        64,
    )
    .await;
    let pool_c = create_messages_pool_with_concurrency(
        &postgres,
        "one-wave-tertiary",
        20,
        &pool_c_server.base_url,
        64,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 128,
        retry_max_attempts: 3,
        retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_count: 0,
        server_error_cooldown_secs: 30,
        transient_failure_priority_penalty: 20,
        ..AccountsConfig::default()
    };

    let mut first_route = test_route("claude-sonnet-4-6");
    first_route.ctx.request_id = "req_one_wave_first".to_string();
    first_route.ctx.error_id = "err_one_wave_first".to_string();
    replace_test_route_budget(&mut first_route, Arc::new(InferenceAttemptBudget::new(4)));
    let first = timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config.clone(), first_route),
    )
    .await
    .expect("first wave should finish");
    assert!(
        matches!(first, AccountForwardOutcome::FinalError(_)),
        "when every configured pool fails once, the first request can fail"
    );
    assert_eq!(pool_a_server.snapshot(), 1);
    assert_eq!(pool_b_server.snapshot(), 1);
    assert_eq!(pool_c_server.snapshot(), 1);

    for pool in [&pool_a, &pool_b, &pool_c] {
        let runtime = manager
            .load_pool_runtime_snapshot(pool.id, &[])
            .await
            .expect("read runtime after one transient wave");
        assert_eq!(
            runtime.pool_cooldown_remaining_secs, 0,
            "ordinary one-wave 502 must not hard-cool pool {}",
            pool.name
        );
        assert_eq!(
            runtime.transient_failure_streak, 1,
            "ordinary one-wave 502 should only soft-penalize pool {}",
            pool.name
        );
    }

    let mut recovered_route = test_route("claude-sonnet-4-6");
    recovered_route.ctx.request_id = "req_one_wave_recovered".to_string();
    recovered_route.ctx.error_id = "err_one_wave_recovered".to_string();
    replace_test_route_budget(
        &mut recovered_route,
        Arc::new(InferenceAttemptBudget::new(4)),
    );
    let recovered = timeout(
        Duration::from_millis(750),
        manager.forward_with_failover_result(config, recovered_route),
    )
    .await
    .expect("recovered pools must be callable immediately after the transient wave");
    match recovered {
        AccountForwardOutcome::Response(response) => {
            assert_eq!(response.status(), StatusCode::OK);
        }
        AccountForwardOutcome::FinalError(error) => {
            panic!("recovered transient pools should not remain blacked out: {error:?}")
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_retry_after_header_records_soft_failure_without_pool_cooldown() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("4"));
    let failing = ExternalMessagesFakeServer::start_with_headers(
        StatusCode::TOO_MANY_REQUESTS,
        headers,
        fake_external_error_body("rate limited"),
    )
    .await;
    let pool =
        create_messages_pool(&postgres, "retry-after-real-cooldown", 1, &failing.base_url).await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 4,
        retry_max_attempts: 1,
        same_pool_retry_count: 0,
        ..AccountsConfig::default()
    };
    let mut route = test_route("claude-sonnet-4-6");
    route.ctx.request_id = "req_retry_after_real_cooldown".to_string();
    route.ctx.error_id = "err_retry_after_real_cooldown".to_string();
    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(2)));
    let model_cooldown_candidates = route.model_cooldown_candidates();

    let outcome = timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, route),
    )
    .await
    .expect("rate-limit fake upstream request should finish");
    assert!(
        matches!(outcome, AccountForwardOutcome::FinalError(_)),
        "single rate-limited pool should return a final error"
    );
    assert_eq!(failing.snapshot(), 1);

    let runtime = manager
        .load_pool_runtime_snapshot(pool.id, &model_cooldown_candidates)
        .await
        .expect("read pool runtime snapshot");
    assert_eq!(
        runtime.pool_cooldown_remaining_secs, 0,
        "ordinary 429 must not hard-cool the whole account"
    );
    assert_eq!(runtime.pool_cooldown_reason.as_deref(), None);
    assert_eq!(
        runtime.transient_failure_streak, 1,
        "ordinary 429 should only leave a short-lived health penalty"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_soft_failure_streak_accumulates_and_requires_manual_clear_or_ttl() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool_id = 43;

    manager
        .record_account_soft_failure(pool_id, "server_error")
        .await;
    manager
        .record_account_soft_failure(pool_id, "server_error")
        .await;
    let streak = manager
        .redis
        .get_json::<u64>(account_transient_failure_key(pool_id))
        .await
        .unwrap()
        .expect("soft failure streak should exist");
    assert_eq!(streak, 2);
    let reason_streak = manager
        .redis
        .get_json::<u64>(account_transient_failure_reason_key(
            pool_id,
            "server_error",
        ))
        .await
        .unwrap()
        .expect("reason-scoped soft failure streak should exist");
    assert_eq!(reason_streak, 2);

    manager.reset_pool_auto_disable_failure_counts(pool_id);
    timeout(Duration::from_secs(2), async {
        while manager
            .success_reset_tasks_in_flight
            .load(Ordering::Acquire)
            != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("success reset should finish without clearing soft failure streak");

    let after_reset = manager
        .redis
        .get_json::<u64>(account_transient_failure_key(pool_id))
        .await
        .unwrap();
    assert_eq!(
        after_reset,
        Some(2),
        "one later success should not reset accumulated soft failure streak"
    );

    manager
        .redis
        .record_account_quality_sample(pool_id, false, None, None, 0.5, Duration::from_secs(60))
        .await
        .unwrap();

    let cleared = manager.clear_pool_cooldowns(pool_id).await.unwrap();
    assert!(
        cleared >= 1,
        "manual clear should remove soft failure streak and quality state"
    );
    let after_clear = manager
        .redis
        .get_json::<u64>(account_transient_failure_key(pool_id))
        .await
        .unwrap();
    assert!(
        after_clear.is_none(),
        "manual clear should reset the soft failure streak"
    );
    let after_reason_clear = manager
        .redis
        .get_json::<u64>(account_transient_failure_reason_key(
            pool_id,
            "server_error",
        ))
        .await
        .unwrap();
    assert!(
        after_reason_clear.is_none(),
        "manual clear should reset reason-scoped soft failure streak"
    );
    let after_quality_clear = manager
        .redis
        .get_json::<serde_json::Value>(account_quality_key(pool_id))
        .await
        .unwrap();
    assert!(
        after_quality_clear.is_none(),
        "manual clear should reset passive quality state"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_success_reset_coalesces_auto_disable_keys_and_obeys_task_cap() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool_id = 42;
    for reason in ACCOUNT_AUTO_DISABLE_REASONS {
        manager
            .redis
            .incr_with_ttl(
                format!("account:{pool_id}:auto_disable_failures:{reason}"),
                60,
            )
            .await
            .unwrap();
    }
    manager
        .redis
        .incr_with_ttl(account_transient_failure_key(pool_id), 60)
        .await
        .unwrap();
    let started_before = manager.success_reset_tasks_started.load(Ordering::Acquire);
    for _ in 0..10_000 {
        manager.reset_pool_auto_disable_failure_counts(pool_id);
    }
    timeout(Duration::from_secs(2), async {
        while manager
            .success_reset_tasks_in_flight
            .load(Ordering::Acquire)
            != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the one coalesced reset task must finish");
    assert_eq!(
        manager
            .success_reset_tasks_started
            .load(Ordering::Acquire)
            .saturating_sub(started_before),
        1
    );
    for reason in ACCOUNT_AUTO_DISABLE_REASONS {
        let value = manager
            .redis
            .get_json::<u64>(format!("account:{pool_id}:auto_disable_failures:{reason}"))
            .await
            .unwrap();
        assert!(value.is_none(), "reason {reason} must be cleared");
    }
    let transient = manager
        .redis
        .get_json::<u64>(account_transient_failure_key(pool_id))
        .await
        .unwrap();
    assert_eq!(
        transient,
        Some(1),
        "single successes must not erase soft failure health evidence during intermittent turbulence"
    );

    let held_permits = futures::future::join_all(
        (0..ACCOUNT_SUCCESS_RESET_MAX_TASKS)
            .map(|_| manager.success_reset_semaphore.clone().acquire_owned()),
    )
    .await
    .into_iter()
    .map(|result| result.unwrap())
    .collect::<Vec<_>>();
    let capped_before = manager.success_reset_tasks_started.load(Ordering::Acquire);
    for id in 10_000..10_128 {
        manager.reset_pool_auto_disable_failure_counts(id);
    }
    assert_eq!(
        manager.success_reset_tasks_started.load(Ordering::Acquire),
        capped_before,
        "no task may be spawned after the hard task cap is exhausted"
    );
    drop(held_permits);
    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
async fn l2_all_pools_degraded_still_serves_traffic_without_emptying_candidates() {
    // 用户要求的核心保证之一：账号整体不稳定时，尽可能保证可用。
    // 全体一起慢的场景下，相对中位数归一化必须让所有池都不被额外降权。
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let slow_a =
        PatternExternalMessagesFakeServer::slow_success(Duration::from_millis(120), "slow-a").await;
    let slow_b =
        PatternExternalMessagesFakeServer::slow_success(Duration::from_millis(130), "slow-b").await;
    let slow_c =
        PatternExternalMessagesFakeServer::slow_success(Duration::from_millis(125), "slow-c").await;

    let pool_a =
        create_messages_pool_with_concurrency(&postgres, "l2-allslow-a", 5, &slow_a.base_url, 512)
            .await;
    let pool_b =
        create_messages_pool_with_concurrency(&postgres, "l2-allslow-b", 5, &slow_b.base_url, 512)
            .await;
    let pool_c =
        create_messages_pool_with_concurrency(&postgres, "l2-allslow-c", 5, &slow_c.base_url, 512)
            .await;

    let config = l2_quality_config();

    let warmup = run_quality_wave(&manager, &config, "l2_allslow_warm", L2_WAVE_SIZE).await;
    assert_eq!(count_successes(&warmup), L2_WAVE_SIZE);
    assert!(
        wait_for_quality_samples(
            &manager,
            &[pool_a.id, pool_b.id, pool_c.id],
            config.quality_min_samples
        )
        .await,
        "质量样本必须落盘"
    );

    let before = [
        slow_a.snapshot().0,
        slow_b.snapshot().0,
        slow_c.snapshot().0,
    ];
    let outcomes = run_quality_wave(&manager, &config, "l2_allslow_hot", L2_WAVE_SIZE).await;
    assert_eq!(
        count_successes(&outcomes),
        L2_WAVE_SIZE,
        "全体劣化时必须仍然全部可用——这是'降级时保证可用'的底线"
    );

    let after = [
        slow_a.snapshot().0,
        slow_b.snapshot().0,
        slow_c.snapshot().0,
    ];
    for (index, (before, after)) in before.iter().zip(after.iter()).enumerate() {
        assert!(
            after > before,
            "全体一起慢时第 {index} 个池仍应分到流量，不得被中位数归一化误判为差池"
        );
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
async fn l2_failing_pool_is_probationed_then_recovers_and_regains_traffic() {
    async fn settled_recovery_state(
        manager: &DispatchManager,
        pools: &[u64; 2],
        mocks: [&PatternExternalMessagesFakeServer; 2],
        phase: &str,
    ) -> Vec<PoolRuntimeSnapshot> {
        // 采样允许在 256 并发下丢弃超限任务；拿全许可只等待真实已接受的写入。
        let quality_permits = timeout(
            Duration::from_secs(5),
            manager.quality_sample_semaphore.clone().acquire_many_owned(
                crate::dispatch::health::ACCOUNT_QUALITY_SAMPLE_MAX_TASKS as u32,
            ),
        )
        .await
        .expect("恢复夹具必须等到已有质量与避让写入结束")
        .expect("质量采样 semaphore 不应关闭");
        let snapshots = timeout(Duration::from_secs(5), async {
            loop {
                let mut snapshots = Vec::new();
                for id in pools {
                    snapshots.push(
                        manager
                            .load_pool_runtime_snapshot(*id, &[])
                            .await
                            .expect("读取恢复夹具双方运行态"),
                    );
                }
                let dispatch = manager.dispatch_status().await;
                if snapshots
                    .iter()
                    .all(|state| state.in_flight == 0 && state.global_in_flight == 0)
                    && dispatch.queued_requests == Some(0)
                    && dispatch.pending_redis_releases == 0
                {
                    return snapshots;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("恢复夹具必须等到真实 queue、lease 与待释放工作归零");
        for (mock, state) in mocks.into_iter().zip(&snapshots) {
            let (hits, failures) = mock.snapshot();
            let samples = state
                .quality
                .as_ref()
                .map_or(0, |quality| quality.sample_count);
            eprintln!(
                "recovery phase={phase} hits={hits} failures={failures} settled_samples={samples} state={state:?}"
            );
            assert!(
                samples > 0 && samples <= hits,
                "恢复夹具样本必须来自实际上游命中：phase={phase} hits={hits} samples={samples}"
            );
        }
        drop(quality_permits);
        snapshots
    }

    // D3 全轨迹：一个池先持续失败被降级，随后上游恢复，
    // 它必须靠探测流量拿回样本、走完恢复爬坡、重新承担流量。
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // fail_first：前 N 次失败，之后恢复正常——模拟"一段时间后恢复"。
    //
    // 预算必须小于阶段一实际打到这个池的请求数（约 L2_WAVE_SIZE/2），
    // 否则失败会渗进探测期与恢复期，池被反复重新降级——
    // 那测的就不是"恢复"，而是"上游还在坏"。
    let flaky = PatternExternalMessagesFakeServer::fail_first(
        FLAKY_FAILURE_BUDGET,
        StatusCode::BAD_GATEWAY,
        "temporary upstream failure",
        "flaky-recovered",
    )
    .await;
    let healthy = PatternExternalMessagesFakeServer::always_success("healthy-peer").await;

    let flaky_pool =
        create_messages_pool_with_concurrency(&postgres, "l2-flaky", 5, &flaky.base_url, 512).await;
    let healthy_pool =
        create_messages_pool_with_concurrency(&postgres, "l2-healthy", 5, &healthy.base_url, 512)
            .await;

    // 压缩时间参数：Redis TTL 不随 tokio::time::pause 前进（矩阵 §2 调研结论），
    // 因此必须把避让窗口压到秒级并配合真实 sleep。
    let mut config = l2_quality_config();
    config.degrade_probation_secs = 2;
    config.max_probation_secs = 2;
    config.recovery_ramp_secs = 1;
    config.degrade_window_secs = 2;
    config.probe_share_percent = 20;
    config.degrade_error_rate_threshold = 0.5;

    // 阶段一：制造持续失败，触发降级
    //
    // 降级只在选池时按已落盘的质量样本判定，样本写入是 detached task。
    // 直接打 256 并发时，所有请求可能在任何失败样本落盘前就完成选池，
    // 这一轮就判定不到降级（测试因此偶发失败）。先用一小波预热，
    // 等两个池都有足够样本，主波次开始选池时失败率落差就已可见。
    let mut warmed_up = false;
    for round in 0..5 {
        let _ =
            run_quality_wave(&manager, &config, &format!("l2_recover_warmup_{round}"), 16).await;
        if wait_for_quality_samples(
            &manager,
            &[flaky_pool.id, healthy_pool.id],
            config.quality_min_samples,
        )
        .await
        {
            warmed_up = true;
            break;
        }
    }
    assert!(warmed_up, "预热后两个池都必须有足够的质量样本");
    let _ = run_quality_wave(&manager, &config, "l2_recover_fail", L2_WAVE_SIZE).await;
    assert!(
        wait_for_quality_samples(
            &manager,
            &[flaky_pool.id, healthy_pool.id],
            config.quality_min_samples
        )
        .await,
        "质量样本必须落盘"
    );

    // 轮询等待降级状态写入（同样是 detached task）
    let mut probationed = false;
    for _ in 0..100 {
        if pool_quality(&manager, flaky_pool.id)
            .await
            .is_some_and(|quality| quality.probation_until_ms.is_some())
        {
            probationed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        probationed,
        "持续失败的池必须被标记为临时降级；这是'长时间质量差就降低调度优先级'的落地"
    );

    // 阶段二：降级期内，健康池应承担绝大部分流量，
    // 但失败池仍必须收到少量探测流量（否则无法自证恢复）。
    let flaky_before = flaky.snapshot().0;
    let _ = run_quality_wave(&manager, &config, "l2_recover_probe", L2_WAVE_SIZE).await;
    let flaky_probe_delta = flaky.snapshot().0 - flaky_before;
    let diagnostic = manager
        .load_pool_runtime_snapshot(flaky_pool.id, &[])
        .await
        .map(|runtime| {
            format!(
                "cooldown_secs={} reason={:?} streak={} quality={:?}",
                runtime.pool_cooldown_remaining_secs,
                runtime.pool_cooldown_reason,
                runtime.transient_failure_streak,
                runtime.quality,
            )
        })
        .unwrap_or_else(|err| format!("runtime snapshot failed: {err}"));
    assert!(
        flaky_probe_delta > 0,
        "被降级的池必须保留探测流量，否则临时降级会变成永久放逐；运行态：{diagnostic}"
    );
    assert!(
        flaky_probe_delta < L2_WAVE_SIZE as u64,
        "被降级的池不应再承担主要流量，实际 {flaky_probe_delta}/{L2_WAVE_SIZE}"
    );

    let recovery_pool_ids = [flaky_pool.id, healthy_pool.id];
    settled_recovery_state(
        &manager,
        &recovery_pool_ids,
        [&flaky, &healthy],
        "after_probe",
    )
    .await;
    for wave in 0..8 {
        if flaky.snapshot().1 == FLAKY_FAILURE_BUDGET {
            break;
        }
        let before = [flaky.snapshot(), healthy.snapshot()];
        let outcomes = run_quality_wave(
            &manager,
            &config,
            &format!("l2_recover_exhaust_failures_{wave}"),
            L2_WAVE_SIZE,
        )
        .await;
        let failed_outcomes = L2_WAVE_SIZE - count_successes(&outcomes);
        drop(outcomes);
        let phase = format!("exhaust_failures_{wave}");
        settled_recovery_state(&manager, &recovery_pool_ids, [&flaky, &healthy], &phase).await;
        eprintln!(
            "recovery phase={phase} before={before:?} after={:?} failed_outcomes={failed_outcomes}",
            [flaky.snapshot(), healthy.snapshot()]
        );
    }
    assert_eq!(
        flaky.snapshot().1,
        FLAKY_FAILURE_BUDGET,
        "恢复前必须通过真实调度耗尽注入失败，不能把仍在失败的上游当作已恢复"
    );

    // 阶段三：等到池真正重新具备承接主流量的资格。
    //
    // 这里必须等**两个独立的窗口**都过去，不能只等避让窗口：
    // - 新增的避让窗口（本测试压到 2 秒）；
    // - 既有的瞬态失败连击窗口 `ACCOUNT_TRANSIENT_FAILURE_WINDOW_SECS`（30 秒，
    //   硬编码常量，不可配置）。连击只要还在，有效优先级就被抬高，
    //   池会停留在最优层之外，只能靠探测流量存活。
    //
    // Redis TTL 不随 tokio::time::pause 前进（矩阵 §2 调研结论），
    // 因此只能真实 sleep。轮询到连击清零即可提前结束，不必固定睡满 30 秒。
    let mut streak_cleared = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let runtime = manager
            .load_pool_runtime_snapshot(flaky_pool.id, &[])
            .await
            .expect("读取恢复期运行态");
        let probation_over = runtime
            .quality
            .as_ref()
            .is_none_or(|quality| !quality.is_in_probation(account_now_ms()));
        if runtime.transient_failure_streak == 0 && probation_over {
            streak_cleared = true;
            break;
        }
    }
    assert!(
        streak_cleared,
        "瞬态失败连击与避让窗口都应在轮询窗口内自然过期"
    );

    let mut recovery_deltas = Vec::new();
    for wave in 0..3 {
        let before = flaky.snapshot().0;
        let failures_before = [flaky.snapshot().1, healthy.snapshot().1];
        let states_before = settled_recovery_state(
            &manager,
            &recovery_pool_ids,
            [&flaky, &healthy],
            &format!("before_recovery_{wave}"),
        )
        .await;
        let outcomes = run_quality_wave(
            &manager,
            &config,
            &format!("l2_recover_back_{wave}"),
            L2_WAVE_SIZE,
        )
        .await;
        let failed_outcomes = L2_WAVE_SIZE - count_successes(&outcomes);
        let failures_after = [flaky.snapshot().1, healthy.snapshot().1];
        eprintln!(
            "recovery wave={wave} failures_before={failures_before:?} failures_after={failures_after:?} failed_outcomes={failed_outcomes} states_before={states_before:?}"
        );
        assert_eq!(
            count_successes(&outcomes),
            L2_WAVE_SIZE,
            "上游恢复后全部请求应成功"
        );
        drop(outcomes);
        let states_after = settled_recovery_state(
            &manager,
            &recovery_pool_ids,
            [&flaky, &healthy],
            &format!("after_recovery_{wave}"),
        )
        .await;
        assert_eq!(
            failures_after, failures_before,
            "恢复波不能再消耗注入失败预算：wave={wave} states_after={states_after:?}"
        );
        recovery_deltas.push(flaky.snapshot().0 - before);
    }

    // 断言的是"**回到与健康池平起平坐**"，不是"逐轮持续上升"。
    //
    // 实测三轮份额形如 [137, 123, 130]/256——池在第一轮就已恢复到 ~50% 并在
    // 平价附近抖动。单调上升断言在这里必然 flaky：没有上升空间了。
    // 恢复波开始前已确认注入失败耗尽、后台采样收敛与连击自然过期。
    //
    // 同理刻意**不**拿"探测期份额"当基准：探测期是 probe_share_percent 的
    // 固定配额（20% × 256 ≈ 51），与恢复中挣到的份额量级相撞，
    // 实测会在 47/51 这种边界上随机翻面。
    let last = recovery_deltas[recovery_deltas.len() - 1];
    let healthy_last_wave = L2_WAVE_SIZE as u64 - last;
    let recovery_runtime = manager
        .load_pool_runtime_snapshot(flaky_pool.id, &[])
        .await
        .expect("读取最终恢复态");
    assert!(
        last > 0 && healthy_last_wave > 0,
        "恢复末轮两个池都应在承接流量：恢复池 {last} 次，健康池 {healthy_last_wave} 次；全部恢复轮次 {recovery_deltas:?}；最终运行态 {recovery_runtime:?}"
    );
    // 平价区间放宽到 [25%, 75%]：Top-K 加权随机用未播种 fastrand，
    // 只能断言统计区间，不能断言精确份额（矩阵 §2 防 flaky 纪律第 2 条）。
    let last_share = last as f64 / L2_WAVE_SIZE as f64;
    assert!(
        (0.25..=0.75).contains(&last_share),
        "恢复完成后应与健康池大致平分流量，实际份额 {last_share:.3}（全部轮次 {recovery_deltas:?}）"
    );
    // 先确认 mock 的失败预算确实已经用尽——否则"仍在避让"是上游真的还在失败，
    // 那是测试夹具没造好，不是调度逻辑的问题。
    let (_, total_failures) = flaky.snapshot();
    assert_eq!(
        total_failures, FLAKY_FAILURE_BUDGET,
        "恢复阶段开始前 mock 的失败预算应已耗尽，否则上游仍在真实失败"
    );
    let recovered_quality = pool_quality(&manager, flaky_pool.id)
        .await
        .expect("恢复后必须仍有质量状态");
    assert!(
        !recovered_quality.is_in_probation(account_now_ms()),
        "恢复后不应仍处于避让期"
    );
    assert!(
        recovered_quality.recent_error_rate < 0.9,
        "持续成功应把失败率 EWMA 压下来，实际 {}",
        recovered_quality.recent_error_rate
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
async fn l2_quality_composes_with_existing_transient_failure_penalty() {
    // 既有的"瞬态失败临时降权"（硬分层内的有效优先级惩罚）
    // 必须与新的质量评分同时生效且不互相破坏。
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = PatternExternalMessagesFakeServer::always_fail(
        StatusCode::BAD_GATEWAY,
        "temporary upstream failure",
    )
    .await;
    let healthy = PatternExternalMessagesFakeServer::always_success("mixed-healthy").await;

    // 失败池优先级更高：只有既有的瞬态降权 + 新的质量降级共同作用，
    // 流量才会转移到优先级更低的健康池。
    let failing_pool = create_messages_pool_with_concurrency(
        &postgres,
        "l2-mixed-failing",
        1,
        &failing.base_url,
        512,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "l2-mixed-healthy",
        10,
        &healthy.base_url,
        512,
    )
    .await;

    let mut config = l2_quality_config();
    // 保留既有因子：瞬态失败降权 20 级，足以跨越 1 → 10 的优先级差。
    config.transient_failure_priority_penalty = 20;
    config.retry_max_attempts = 2;

    let first = run_quality_wave(&manager, &config, "l2_mixed_first", L2_WAVE_SIZE).await;
    assert!(
        count_successes(&first) > 0,
        "有健康备池时，重试应能把请求救回来"
    );
    assert!(
        wait_for_quality_samples(&manager, &[failing_pool.id], config.quality_min_samples).await,
        "失败池的质量样本必须落盘"
    );

    let healthy_before = healthy.snapshot().0;
    let outcomes = run_quality_wave(&manager, &config, "l2_mixed_second", L2_WAVE_SIZE).await;
    assert_eq!(
        count_successes(&outcomes),
        L2_WAVE_SIZE,
        "既有瞬态降权与质量降级共同作用后，流量应稳定落在健康池上"
    );
    let healthy_delta = healthy.snapshot().0 - healthy_before;
    assert!(
        healthy_delta >= L2_WAVE_SIZE as u64,
        "健康池应承担全部流量，实际 {healthy_delta} 次"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
async fn l2_quality_disabled_keeps_legacy_priority_routing_under_load() {
    // 矩阵 §4 规定这是**最先必须通过**的用例：
    // 新功能不生效只是没收益，旧逻辑被破坏是事故。
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    // 主池慢且优先级高，备池快但优先级低。
    // 关闭质量感知后，必须严格按优先级走——慢不构成让位的理由。
    let slow_primary =
        PatternExternalMessagesFakeServer::slow_success(Duration::from_millis(120), "slow-primary")
            .await;
    let fast_backup = PatternExternalMessagesFakeServer::always_success("fast-backup").await;

    create_messages_pool_with_concurrency(
        &postgres,
        "l2-off-primary",
        1,
        &slow_primary.base_url,
        512,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "l2-off-backup",
        10,
        &fast_backup.base_url,
        512,
    )
    .await;

    let mut config = l2_quality_config();
    config.quality_aware_scheduling_enabled = false;

    let outcomes = run_quality_wave(&manager, &config, "l2_off", L2_WAVE_SIZE).await;
    assert_eq!(
        count_successes(&outcomes),
        L2_WAVE_SIZE,
        "关闭质量感知时全部请求仍应成功"
    );

    let (primary_hits, _) = slow_primary.snapshot();
    let backup_hits = fast_backup.snapshot().0;
    assert_eq!(
        primary_hits as usize, L2_WAVE_SIZE,
        "主开关关闭时必须严格按优先级路由到主池，实际主池 {primary_hits} 次"
    );
    assert_eq!(
        backup_hits, 0,
        "主开关关闭时低优先级备池不得分流，实际 {backup_hits} 次"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
async fn l2_quality_never_promotes_a_lower_priority_tier_under_load() {
    // 这是 P0-b 那个被既有测试捕获的缺陷的 L2 版本：
    // 主池又慢又差，备池又快又好，但只要主池还能用，就不该让位。
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let slow_primary = PatternExternalMessagesFakeServer::slow_success(
        Duration::from_millis(150),
        "slow-but-primary",
    )
    .await;
    let fast_backup = PatternExternalMessagesFakeServer::always_success("fast-backup").await;

    let primary_pool = create_messages_pool_with_concurrency(
        &postgres,
        "l2-tier-primary",
        1,
        &slow_primary.base_url,
        512,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "l2-tier-backup",
        10,
        &fast_backup.base_url,
        512,
    )
    .await;

    let config = l2_quality_config();

    let warmup = run_quality_wave(&manager, &config, "l2_prio_warm", L2_WAVE_SIZE).await;
    assert_eq!(count_successes(&warmup), L2_WAVE_SIZE);
    assert!(
        wait_for_quality_samples(&manager, &[primary_pool.id], config.quality_min_samples).await,
        "主池质量样本必须落盘"
    );

    let backup_before = fast_backup.snapshot().0;
    let outcomes = run_quality_wave(&manager, &config, "l2_prio_hot", L2_WAVE_SIZE).await;
    assert_eq!(count_successes(&outcomes), L2_WAVE_SIZE);

    let backup_delta = fast_backup.snapshot().0 - backup_before;
    assert_eq!(
        backup_delta, 0,
        "主池只是慢、并未失败时，质量分不得把低优先级备池提上来，实际备池收到 {backup_delta} 次"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
async fn l2_quality_shifts_traffic_to_the_faster_pool_within_one_priority_tier() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let slow = PatternExternalMessagesFakeServer::slow_success(
        Duration::from_millis(150),
        "l2-slow-but-ok",
    )
    .await;
    let fast = PatternExternalMessagesFakeServer::always_success("l2-fast-ok").await;

    // 关键：两个池**同优先级**，质量是唯一的区分因素。
    let slow_pool =
        create_messages_pool_with_concurrency(&postgres, "l2-tier-slow", 5, &slow.base_url, 512)
            .await;
    let fast_pool =
        create_messages_pool_with_concurrency(&postgres, "l2-tier-fast", 5, &fast.base_url, 512)
            .await;

    let config = l2_quality_config();

    // 第一轮：质量数据为空，两池应大致均分（此时没有任何倾向性依据）。
    let warmup = run_quality_wave(&manager, &config, "l2_tier_warm", L2_WAVE_SIZE).await;
    assert_eq!(
        count_successes(&warmup),
        L2_WAVE_SIZE,
        "两个池都健康时全部请求应成功"
    );
    assert!(
        wait_for_quality_samples(
            &manager,
            &[slow_pool.id, fast_pool.id],
            (L2_WAVE_SIZE / 4) as u64
        )
        .await,
        "每个池都需要至少四分之一波次的质量样本，避免 detached warmup 尚未落盘就开始热流量"
    );

    let (slow_before, _) = slow.snapshot();
    let (fast_before, _) = fast.snapshot();

    // 第二轮：质量数据已形成，流量应显著偏向快池。
    let outcomes = run_quality_wave(&manager, &config, "l2_tier_hot", L2_WAVE_SIZE).await;
    assert_eq!(
        count_successes(&outcomes),
        L2_WAVE_SIZE,
        "质量调度不得让健康池上的请求失败"
    );

    let slow_delta = slow.snapshot().0 - slow_before;
    let fast_delta = fast.snapshot().0 - fast_before;
    let slow_quality = pool_quality(&manager, slow_pool.id).await;
    let fast_quality = pool_quality(&manager, fast_pool.id).await;
    assert!(
        fast_delta > slow_delta,
        "同优先级下流量应偏向更快的池：快池 {fast_delta} 次 vs 慢池 {slow_delta} 次；快池质量 {fast_quality:?}；慢池质量 {slow_quality:?}"
    );
    // 只断言"显著偏向"而非精确比例：Top-K 加权随机用未播种 fastrand。
    assert!(
        slow_delta > 0,
        "慢池不应被完全饿死（它只是慢，不是坏），实际 {slow_delta} 次"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "timing-sensitive: flakes on loaded CI runners; run by the non-blocking 'Timing-sensitive tests' CI job"]
async fn l2_single_remaining_pool_is_never_starved_even_when_failing() {
    // 极端场景：只剩一个池且它一直在失败。候选集必须不清空——
    // 即使它很差，它也是唯一的希望。
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let only =
        PatternExternalMessagesFakeServer::always_fail(StatusCode::BAD_GATEWAY, "upstream is down")
            .await;
    let pool =
        create_messages_pool_with_concurrency(&postgres, "l2-only-bad", 1, &only.base_url, 512)
            .await;

    let config = l2_quality_config();

    // 先打一轮把失败率拉满并触发降级
    let first = run_quality_wave(&manager, &config, "l2_only_first", 64).await;
    assert_eq!(count_successes(&first), 0, "上游全失败时不应有成功");
    assert!(
        wait_for_quality_samples(&manager, &[pool.id], config.quality_min_samples).await,
        "失败样本也必须落盘"
    );

    let hits_before = only.snapshot().0;
    // 第二轮：即使已被降级，唯一的池仍必须继续收到请求。
    let _ = run_quality_wave(&manager, &config, "l2_only_second", 64).await;
    let hits_after = only.snapshot().0;
    assert!(
        hits_after > hits_before,
        "唯一可用的池即使被降级也必须继续收到流量，否则服务直接不可用；\
         降级前 {hits_before} 次，降级后 {hits_after} 次"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn never_recovering_pool_keeps_being_re_probationed() {
    // D3 "永不恢复"：每次避让到期后失败率仍超标，层级必须持续递增、
    // 避让时长持续拉长，直至上限。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        degrade_probation_secs: 100,
        max_probation_secs: 400,
        ..Default::default()
    };

    let mut level = 0u32;
    let mut now_ms = 0i64;
    let mut observed = Vec::new();
    for _ in 0..5 {
        match evaluate_account_degrade(&degrade_state(1.0, level), &config, now_ms) {
            AccountDegradeDecision::Probation {
                until_ms,
                level: next_level,
                ..
            } => {
                observed.push((until_ms - now_ms) / 1_000);
                level = next_level;
                now_ms = until_ms + 1;
            }
            other => panic!("持续失败必须持续降级，实际 {other:?}"),
        }
    }
    assert_eq!(observed, vec![100, 200, 400, 400, 400]);
}

#[test]
fn pool_auto_disable_policy_can_override_global_switch() {
    let mut config = AccountsConfig {
        auto_disable_enabled: false,
        ..Default::default()
    };

    assert!(!pool_auto_disable_policy_enabled(
        AutoDisablePolicy::Inherit,
        &config
    ));
    assert!(pool_auto_disable_policy_enabled(
        AutoDisablePolicy::Enabled,
        &config
    ));
    assert!(!pool_auto_disable_policy_enabled(
        AutoDisablePolicy::Disabled,
        &config
    ));

    config.auto_disable_enabled = true;
    assert!(pool_auto_disable_policy_enabled(
        AutoDisablePolicy::Inherit,
        &config
    ));
}

#[test]
fn probationary_pool_still_receives_probe_traffic_outside_top_k() {
    // 核心回归：Top-K = 3 且有 3 个健康池时，被避让的池会排在第 4 位，
    // 纯罚分方案会让它拿到**零**流量，从而永远无法自证恢复。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        quality_top_k: 3,
        probe_share_percent: 10,
        ..Default::default()
    };

    let candidates = vec![
        scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.0, Some(210.0), Some(1_050.0)),
        scored_pool(3, 1, 0.0, Some(220.0), Some(1_100.0)),
        probationary_pool(4, 1, 10_000),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    let probe_share = shares.get(&4).copied().unwrap_or(0.0);
    assert!(
        probe_share > 0.05 && probe_share < 0.16,
        "避让池必须保留约 10% 探测流量，实际 {probe_share:.3}"
    );
}

#[test]
fn probe_share_zero_gives_probationary_pool_no_traffic() {
    // 探测比例设为 0 时退化为"硬避让"，必须尊重该配置。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        quality_top_k: 3,
        probe_share_percent: 0,
        ..Default::default()
    };

    let candidates = vec![
        scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.0, Some(210.0), Some(1_050.0)),
        scored_pool(3, 1, 0.0, Some(220.0), Some(1_100.0)),
        probationary_pool(4, 1, 10_000),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    assert_eq!(shares.get(&4).copied().unwrap_or(0.0), 0.0);
}

#[test]
fn probe_traffic_never_crosses_priority_tiers() {
    // 探测流量只在最优优先级层内发生：一个低优先级的避让池
    // 不得借探测通道抢到高优先级层的流量。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        probe_share_percent: 50,
        ..Default::default()
    };

    let candidates = vec![
        scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)),
        probationary_pool(2, 5, 10_000),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    assert_eq!(
        shares.get(&2).copied().unwrap_or(0.0),
        0.0,
        "低优先级层的避让池不得通过探测通道越层抢流量"
    );
}

#[test]
fn probe_traffic_reaches_a_pool_demoted_by_its_failure_streak() {
    // L2 捕获的缺陷：被降级的池通常同时背着既有的瞬态失败连击，
    // 连击会抬高有效优先级把它挤出最优层，于是层内探测永远抽不到它。
    //
    // 这与"用户配置的低优先级"必须区别对待：
    // 这个池的**基础优先级与主池相同**，只是被系统的失败惩罚降了下去。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        probe_share_percent: 20,
        transient_failure_priority_penalty: 20,
        ..Default::default()
    };

    let healthy = scored_pool(1, 5, 0.0, Some(200.0), Some(1_000.0));
    let mut demoted = probationary_pool(2, 5, 10_000);
    // 同样的基础优先级 5，但背着 3 连击 → 有效优先级 5 + 60 = 65
    demoted.transient_failure_streak = 3;

    let shares = selection_shares(&[healthy, demoted], &config, 0, DISTRIBUTION_ROUNDS);
    let probe_share = shares.get(&2).copied().unwrap_or(0.0);
    assert!(
        probe_share > 0.1 && probe_share < 0.3,
        "被连击挤出最优层的避让池仍须获得探测流量，否则它永远拿不到样本自证恢复，实际 {probe_share:.3}"
    );
}

#[test]
fn probe_traffic_still_respects_user_configured_priority_for_demoted_pools() {
    // 边界：一个池既是用户配置的低优先级、又背着连击、还在避让期。
    // 用户意图优先——它不该拿到探测流量。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        probe_share_percent: 50,
        transient_failure_priority_penalty: 20,
        ..Default::default()
    };

    let healthy = scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0));
    let mut demoted_backup = probationary_pool(2, 9, 10_000);
    demoted_backup.transient_failure_streak = 3;

    let shares = selection_shares(&[healthy, demoted_backup], &config, 0, DISTRIBUTION_ROUNDS);
    assert_eq!(
        shares.get(&2).copied().unwrap_or(0.0),
        0.0,
        "用户配置为低优先级的备用池不得因为处于避让期就获得探测流量"
    );
}

#[test]
fn quality_baseline_ignores_lower_priority_pools() {
    let config = quality_enabled_config();
    let candidates = vec![
        // 最优层：质量差异必须仍然影响排序。
        scored_pool(1, 1, 0.0, Some(100.0), Some(100.0)),
        scored_pool(2, 1, 0.0, Some(1_000.0), Some(1_000.0)),
        // 备用层的极慢账号不应扭曲主层中位数。
        scored_pool(3, 5, 0.0, Some(100_000.0), Some(100_000.0)),
        scored_pool(4, 5, 0.0, Some(100_000.0), Some(100_000.0)),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    let fast = shares.get(&1).copied().unwrap_or(0.0);
    let slow = shares.get(&2).copied().unwrap_or(0.0);
    assert!(
        fast > slow,
        "低优先级池的延迟不得稀释最优层质量排序：fast={fast:.3} slow={slow:.3}"
    );
    assert!(
        !shares.contains_key(&3) && !shares.contains_key(&4),
        "低优先级池仍不得越过硬分层"
    );
}

#[test]
fn quality_config_serializes_with_the_camel_case_keys_the_ui_sends() {
    // 锁定前后端配置键契约：前端 ui/src/types/api.ts 按这些 camelCase 键提交，
    // 任一侧改名都会让设置被 serde 默认值静默吞掉——用户会以为保存成功了。
    let config = AccountsConfig::default();
    let value = serde_json::to_value(&config).expect("配置必须可序列化");
    let object = value.as_object().expect("配置必须是 JSON 对象");

    for key in [
        "qualityAwareSchedulingEnabled",
        "qualityEwmaAlpha",
        "qualitySampleTtlSecs",
        "qualityMinSamples",
        "qualityPriorityWeight",
        "qualityLoadWeight",
        "qualityErrorWeight",
        "qualityLatencyWeight",
        "qualityProbationWeight",
        "qualityTopK",
        "degradeWindowSecs",
        "degradeErrorRateThreshold",
        "degradeProbationSecs",
        "maxProbationSecs",
        "probeSharePercent",
        "recoveryRampSecs",
    ] {
        assert!(object.contains_key(key), "缺少前端依赖的配置键 {key}");
    }

    // 主开关默认关闭，避免升级后未经显式同意改变账号调度行为。
    assert_eq!(
        object["qualityAwareSchedulingEnabled"],
        serde_json::Value::Bool(false)
    );
}

#[test]
fn quality_median_handles_even_odd_and_empty_inputs() {
    assert_eq!(median_of([].into_iter()), None);
    assert_eq!(median_of([5.0].into_iter()), Some(5.0));
    assert_eq!(median_of([1.0, 3.0].into_iter()), Some(2.0));
    assert_eq!(median_of([3.0, 1.0, 2.0].into_iter()), Some(2.0));
    // 非有限值必须被剔除而不是污染中位数
    assert_eq!(median_of([f64::NAN, 2.0].into_iter()), Some(2.0));
}

#[test]
fn quality_relative_penalty_only_punishes_worse_than_median() {
    // 只惩罚"比同伴差"，不奖励"比同伴好"——
    // 否则全体一起变慢时会有人被无端降权。
    assert_eq!(
        relative_penalty(Some(100.0), Some(200.0)),
        0.0,
        "优于中位数不罚分"
    );
    assert_eq!(
        relative_penalty(Some(200.0), Some(200.0)),
        0.0,
        "等于中位数不罚分"
    );
    assert!((relative_penalty(Some(400.0), Some(200.0)) - 1.0).abs() < 1e-9);

    // 缺失数据、非法中位数一律不罚分
    assert_eq!(relative_penalty(None, Some(200.0)), 0.0);
    assert_eq!(relative_penalty(Some(200.0), None), 0.0);
    assert_eq!(relative_penalty(Some(200.0), Some(0.0)), 0.0);
    assert_eq!(relative_penalty(Some(f64::NAN), Some(200.0)), 0.0);
    assert_eq!(relative_penalty(Some(f64::INFINITY), Some(200.0)), 0.0);
}

#[test]
fn quality_sampling_counts_genuine_upstream_400s() {
    // 同样是 400，但不是超长请求——这类仍然是上游行为异常，必须计入。
    assert!(external_error_affects_pool_quality(&quality_test_error(
        Some(StatusCode::BAD_REQUEST),
        "upstream rejected the request unexpectedly",
        None
    )));
}

#[test]
fn quality_sampling_counts_upstream_faults() {
    // 真正的上游故障必须全部计入，否则质量曲线只会向好、永远不降级。
    let cases = [
        (
            Some(StatusCode::TOO_MANY_REQUESTS),
            "rate limit",
            Some("rate_limited"),
        ),
        (
            Some(StatusCode::INTERNAL_SERVER_ERROR),
            "server error",
            Some("server_error"),
        ),
        (
            Some(StatusCode::BAD_GATEWAY),
            "bad gateway",
            Some("server_error"),
        ),
        (Some(StatusCode::SERVICE_UNAVAILABLE), "unavailable", None),
        (Some(StatusCode::GATEWAY_TIMEOUT), "timeout", None),
        (
            Some(StatusCode::UNAUTHORIZED),
            "auth failed",
            Some("auth_failed"),
        ),
        // 无 status = 网络层错误（连接失败/超时），是最典型的账号不可用信号。
        (None, "connection reset by peer", None),
    ];
    for (status, message, reason) in cases {
        assert!(
            external_error_affects_pool_quality(&quality_test_error(status, message, reason)),
            "上游故障必须计入健康度: {status:?} {message}"
        );
    }
}

#[test]
fn quality_sampling_ignores_downstream_caused_payload_errors() {
    // 下游自己发了超长请求体导致的 400，责任不在上游账号。
    // 计入健康度会让"用户发了一次长上下文"变成"这个账号不好"，
    // 进而错误降级一个完全健康的账号。
    for message in [
        "input is too long",
        "Prompt is too long for this model",
        "context window is full",
        "content_length_exceeds_threshold",
        "request payload is too large",
    ] {
        assert!(
            !external_error_affects_pool_quality(&quality_test_error(
                Some(StatusCode::BAD_REQUEST),
                message,
                None
            )),
            "下游超长请求不得计入账号健康度: {message}"
        );
    }
}

#[test]
fn quality_sampling_ignores_model_routing_misses() {
    // 模型不匹配是路由/配置问题，不是账号质量问题：
    // 与既有的 should_record_account_soft_failure 判定保持一致，
    // 否则同一个事件会在两套健康度里得出相反结论。
    for reason in ["model_mapping_miss", "model_unavailable"] {
        assert!(
            !external_error_affects_pool_quality(&quality_test_error(
                Some(StatusCode::NOT_FOUND),
                "model not available",
                Some(reason)
            )),
            "{reason} 不得计入账号健康度"
        );
        assert!(
            !should_record_account_soft_failure(reason),
            "质量归因必须与既有软失败判定一致"
        );
    }
    // 模型级 cooldown 关闭时没有 reason，仍必须依据错误正文保持中性。
    for (status, message) in [
        (
            Some(StatusCode::NOT_FOUND),
            "external upstream model is unavailable",
        ),
        (Some(StatusCode::NOT_FOUND), "invalid model id"),
        (
            Some(StatusCode::BAD_REQUEST),
            "requested model is not available",
        ),
    ] {
        assert!(
            !external_error_affects_pool_quality(&quality_test_error(status, message, None)),
            "无 cooldown reason 的模型路由错误不得计入账号健康度: {status:?} {message}"
        );
    }
}

#[test]
fn quality_scheduling_disabled_matches_legacy_selection_exactly() {
    // 主开关关闭时必须走 legacy 路径，与变更前行为完全一致：
    // 只选最优先级 + 最低负载层，且质量数据**完全不影响**结果。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: false,
        ..Default::default()
    };

    // 给低优先级池配极好的质量、高优先级池配极差的质量。
    // 开关关闭时，质量必须被完全忽略，高优先级池仍然全取。
    let candidates = vec![
        scored_pool(1, 1, 0.9, Some(9_000.0), Some(60_000.0)),
        scored_pool(2, 5, 0.0, Some(50.0), Some(200.0)),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    assert_eq!(
        shares.get(&1).copied().unwrap_or(0.0),
        1.0,
        "开关关闭时必须严格按优先级选择，质量数据不得有任何影响"
    );
    assert!(!shares.contains_key(&2), "低优先级池不得被选中");
}

#[test]
fn quality_scheduling_disabled_preserves_legacy_load_balancing() {
    // legacy 的同优先级负载均衡语义必须保持：负载低的胜出。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: false,
        ..Default::default()
    };

    let mut light = test_pool("https://light.example.test", true);
    light.id = 1;
    light.priority = 1;
    light.max_concurrent_requests = 10;
    let mut heavy = test_pool("https://heavy.example.test", true);
    heavy.id = 2;
    heavy.priority = 1;
    heavy.max_concurrent_requests = 10;

    let selected = select_account_candidate(
        vec![candidate(light, 1, 0), candidate(heavy, 8, 0)],
        &config,
        0,
    )
    .expect("必须选出一个池");
    assert_eq!(selected.id, 1, "同优先级下负载低的池必须胜出");
}

#[test]
fn quality_scheduling_empty_candidates_returns_none() {
    let config = AccountsConfig::default();
    assert!(select_account_candidate(Vec::new(), &config, 0).is_none());
}

#[test]
fn quality_scheduling_handles_pools_without_any_quality_data() {
    // 完全无质量记录（Redis 里没有键）时必须退化为中性，不得 panic。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        ..AccountsConfig::default()
    };
    let mut a = test_pool("https://a.example.test", true);
    a.id = 1;
    a.priority = 1;
    let mut b = test_pool("https://b.example.test", true);
    b.id = 2;
    b.priority = 1;

    let shares = selection_shares(
        &[candidate(a, 0, 0), candidate(b, 0, 0)],
        &config,
        0,
        DISTRIBUTION_ROUNDS,
    );
    for id in [1u64, 2] {
        assert!(
            shares.get(&id).copied().unwrap_or(0.0) > 0.3,
            "无质量数据时两池应大致均分"
        );
    }
}

#[test]
fn quality_scheduling_keeps_all_pools_available_when_everyone_is_degraded() {
    // 全体劣化时，相对中位数比较让所有人罚分归零，
    // 候选集**绝不能**被清空——这是"降级时保证可用"的核心。
    let config = quality_enabled_config();
    let candidates = vec![
        scored_pool(1, 1, 0.9, Some(20_000.0), Some(90_000.0)),
        scored_pool(2, 1, 0.9, Some(20_000.0), Some(90_000.0)),
        scored_pool(3, 1, 0.9, Some(20_000.0), Some(90_000.0)),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    for id in [1u64, 2, 3] {
        let share = shares.get(&id).copied().unwrap_or(0.0);
        assert!(
            share > 0.15,
            "全体劣化时不得饿死任何池，池 {id} 份额仅 {share:.3}"
        );
    }
}

#[test]
fn quality_scheduling_never_promotes_lower_priority_tier() {
    // 这是 P0-b 修正的核心：无论质量分差多大，
    // 低优先级层都不得被提拔到高优先级层之上。
    let config = quality_enabled_config();
    let candidates = vec![
        // 高优先级但质量极差
        scored_pool(1, 1, 0.95, Some(30_000.0), Some(120_000.0)),
        // 低优先级但质量完美
        scored_pool(2, 2, 0.0, Some(10.0), Some(50.0)),
        scored_pool(3, 3, 0.0, Some(10.0), Some(50.0)),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    assert_eq!(
        shares.get(&1).copied().unwrap_or(0.0),
        1.0,
        "优先级是硬分层，质量分不得跨层提拔"
    );
}

#[test]
fn quality_scheduling_never_starves_a_probationary_pool() {
    // 避让中的池只是罚分靠后，**不得**被移出候选集，
    // 否则它永远拿不到探测流量、永远无法自证恢复。
    let config = quality_enabled_config();
    let now_ms = 1_000_000;

    let mut healthy = scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0));
    let mut probation = scored_pool(2, 1, 0.0, Some(200.0), Some(1_000.0));
    if let Some(quality) = probation.quality.as_mut() {
        quality.probation_until_ms = Some(now_ms + 60_000);
    }
    let _ = &mut healthy;

    let shares = selection_shares(&[healthy, probation], &config, now_ms, DISTRIBUTION_ROUNDS);
    let probation_share = shares.get(&2).copied().unwrap_or(0.0);
    assert!(
        probation_share > 0.0,
        "避让池必须仍能收到探测流量，实际份额为 0"
    );
    assert!(
        probation_share < 0.15,
        "避让池份额必须显著低于健康池，实际 {probation_share:.3}"
    );
}

#[test]
fn quality_scheduling_ranks_error_rate_above_latency_signals() {
    // 用户明确要求：报错/重试多的判断优先级要**高于**首字等质量曲线。
    // 构造：A 报错但很快，B 不报错但很慢。B 必须胜出。
    let config = quality_enabled_config();
    let candidates = vec![
        // 快但报错
        scored_pool(1, 1, 0.5, Some(50.0), Some(200.0)),
        // 慢但不报错
        scored_pool(2, 1, 0.0, Some(8_000.0), Some(40_000.0)),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    let fast_but_erroring = shares.get(&1).copied().unwrap_or(0.0);
    let slow_but_reliable = shares.get(&2).copied().unwrap_or(0.0);
    assert!(
        slow_but_reliable > fast_but_erroring,
        "失败率必须压过延迟：slow_reliable={slow_but_reliable:.3} fast_erroring={fast_but_erroring:.3}"
    );
}

#[test]
fn quality_scheduling_reorders_within_the_same_priority_tier() {
    // 同一优先级层内，质量好的必须显著占优。
    let config = quality_enabled_config();
    let candidates = vec![
        scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.8, Some(200.0), Some(1_000.0)),
    ];

    let shares = selection_shares(&candidates, &config, 0, DISTRIBUTION_ROUNDS);
    let healthy = shares.get(&1).copied().unwrap_or(0.0);
    let erroring = shares.get(&2).copied().unwrap_or(0.0);
    assert!(
        healthy > erroring,
        "同层内健康池份额必须高于报错池：healthy={healthy:.3} erroring={erroring:.3}"
    );
    assert!(
        healthy > 0.75,
        "失败率权重(100)应让健康池占据绝大多数份额，实际 {healthy:.3}"
    );
}

#[test]
fn quality_scheduling_separates_ttft_and_total_latency_signals() {
    // 首字高 与 总耗时长 是两个独立因子，必须能分别生效。
    let config = quality_enabled_config();

    // 仅首字劣化
    let ttft_only = vec![
        scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.0, Some(6_000.0), Some(1_000.0)),
    ];
    let ttft_shares = selection_shares(&ttft_only, &config, 0, DISTRIBUTION_ROUNDS);
    assert!(
        ttft_shares.get(&1).copied().unwrap_or(0.0) > ttft_shares.get(&2).copied().unwrap_or(0.0),
        "首字劣化必须降低份额"
    );

    // 仅总耗时劣化
    let latency_only = vec![
        scored_pool(3, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(4, 1, 0.0, Some(200.0), Some(30_000.0)),
    ];
    let latency_shares = selection_shares(&latency_only, &config, 0, DISTRIBUTION_ROUNDS);
    assert!(
        latency_shares.get(&3).copied().unwrap_or(0.0)
            > latency_shares.get(&4).copied().unwrap_or(0.0),
        "总耗时劣化必须降低份额（且与首字独立）"
    );
}

#[test]
fn quality_scheduling_still_selects_the_only_pool_even_when_degraded() {
    // 唯一账号即使质量极差也必须继续被选中，否则服务直接不可用。
    let config = quality_enabled_config();
    let candidates = vec![scored_pool(1, 1, 1.0, Some(60_000.0), Some(300_000.0))];

    let selected = select_account_candidate(candidates, &config, 0);
    assert_eq!(
        selected.map(|pool| pool.id),
        Some(1),
        "唯一账号劣化也必须被选中"
    );
}

#[test]
fn quality_scheduling_top_k_larger_than_candidate_count_is_safe() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        quality_top_k: 99,
        ..Default::default()
    };
    let candidates = vec![
        scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.1, Some(300.0), Some(1_200.0)),
    ];
    let shares = selection_shares(&candidates, &config, 0, 500);
    assert_eq!(shares.values().sum::<f64>().round(), 1.0);
}

#[test]
fn quality_scheduling_top_k_one_always_picks_the_best_scoring_pool() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        quality_top_k: 1,
        ..Default::default()
    };
    let candidates = vec![
        scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.9, Some(9_000.0), Some(50_000.0)),
    ];
    let shares = selection_shares(&candidates, &config, 0, 500);
    assert_eq!(
        shares.get(&1).copied().unwrap_or(0.0),
        1.0,
        "top_k=1 时必须确定性地选最优池"
    );
}

#[test]
fn quality_scheduling_treats_insufficient_samples_as_neutral() {
    // 样本不足的池按中性值处理：既不因"没数据"被判差，也不被优待。
    // 否则新加入的账号永远起不来。
    let config = quality_enabled_config();

    let mut cold = test_pool("https://cold.example.test", true);
    cold.id = 1;
    cold.priority = 1;
    cold.max_concurrent_requests = 64;
    // 样本数低于 min_samples(5)，但数据看起来极差
    let cold = quality_candidate(
        cold,
        0,
        0,
        AccountQualityState {
            recent_error_rate: 1.0,
            ttft_ewma_ms: Some(60_000.0),
            latency_ewma_ms: Some(300_000.0),
            sample_count: 2,
            ..Default::default()
        },
    );

    let warm = scored_pool(2, 1, 0.0, Some(200.0), Some(1_000.0));

    let shares = selection_shares(&[cold, warm], &config, 0, DISTRIBUTION_ROUNDS);
    let cold_share = shares.get(&1).copied().unwrap_or(0.0);
    assert!(
        cold_share > 0.2,
        "样本不足的池不得因数据难看被降权，实际份额 {cold_share:.3}"
    );
}

#[test]
fn quality_scheduling_without_samples_preserves_legacy_load_selection() {
    // 开关显式打开但被动采样尚未产生任何合格样本时，必须保持旧的
    // "有效优先级 -> 最低负载" 语义，不能因 Top-K 加权随机改变冷启动流量。
    let config = quality_enabled_config();
    let mut light = test_pool("https://cold-light.example.test", true);
    light.id = 1;
    light.priority = 1;
    light.max_concurrent_requests = 10;
    let mut heavy = test_pool("https://cold-heavy.example.test", true);
    heavy.id = 2;
    heavy.priority = 1;
    heavy.max_concurrent_requests = 10;

    for _ in 0..100 {
        let selected = select_account_candidate(
            vec![
                candidate(light.clone(), 1, 0),
                candidate(heavy.clone(), 8, 0),
            ],
            &config,
            0,
        )
        .expect("无样本的非空候选集必须能选出池");
        assert_eq!(
            selected.id, 1,
            "冷启动无样本时必须保持 legacy 的最低负载选择"
        );
    }
}

#[test]
fn quality_view_marks_cold_start_pools_as_not_scoring() {
    // 样本不足时必须显式告诉运维"这个池的数据还没参与调度"，
    // 否则会误以为调度器在依据一份难看的冷启动数据决策。
    let config = AccountsConfig {
        quality_min_samples: 10,
        ..Default::default()
    };

    let state = AccountQualityState {
        recent_error_rate: 1.0,
        sample_count: 3,
        ..Default::default()
    };
    let view = AccountQualityView::from_state(&state, &config, 0);
    assert!(!view.scoring_active);
    assert_eq!(view.sample_count, 3);
    assert!(!view.in_probation);
    assert_eq!(view.recovery_progress, 1.0);
}

#[test]
fn quality_view_reports_probation_countdown_and_recovery_progress() {
    let config = AccountsConfig {
        quality_min_samples: 5,
        recovery_ramp_secs: 60,
        ..Default::default()
    };

    let state = AccountQualityState {
        recent_error_rate: 0.75,
        ttft_ewma_ms: Some(1_800.0),
        latency_ewma_ms: Some(9_000.0),
        sample_count: 42,
        probation_until_ms: Some(120_000),
        probation_level: 2,
        probation_cleared_at_ms: Some(120_000),
        ..Default::default()
    };

    // 避让期内：剩余秒数向下取整，恢复进度为满（尚未开始爬坡）
    let during = AccountQualityView::from_state(&state, &config, 90_500);
    assert!(during.in_probation);
    assert_eq!(during.probation_remaining_secs, 29);
    assert_eq!(during.probation_level, 2);
    assert!(during.scoring_active);
    assert_eq!(during.recent_error_rate, 0.75);

    // 避让到期后爬坡中段：进度约 50%
    let ramping = AccountQualityView::from_state(&state, &config, 150_000);
    assert!(!ramping.in_probation);
    assert_eq!(ramping.probation_remaining_secs, 0);
    assert!(
        (ramping.recovery_progress - 0.5).abs() < 0.01,
        "爬坡中段进度应约为 0.5，实际 {}",
        ramping.recovery_progress
    );

    // 完全恢复
    let recovered = AccountQualityView::from_state(&state, &config, 200_000);
    assert_eq!(recovered.recovery_progress, 1.0);
}

#[test]
fn recovery_ramp_gradually_restores_traffic_after_probation_expires() {
    // 避让到期不得瞬间全量回流，份额必须随时间单调回升。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        recovery_ramp_secs: 60,
        probe_share_percent: 0,
        ..Default::default()
    };

    let recovered = |elapsed_ms: i64| -> f64 {
        let until_ms = 10_000;
        let mut healed = scored_pool(2, 1, 0.0, Some(200.0), Some(1_000.0));
        if let Some(quality) = healed.quality.as_mut() {
            quality.probation_until_ms = Some(until_ms);
            quality.probation_cleared_at_ms = Some(until_ms);
            quality.probation_level = 1;
        }
        let candidates = vec![scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0)), healed];
        let shares = selection_shares(
            &candidates,
            &config,
            until_ms + elapsed_ms,
            DISTRIBUTION_ROUNDS,
        );
        shares.get(&2).copied().unwrap_or(0.0)
    };

    let just_cleared = recovered(1);
    let half_way = recovered(30_000);
    let fully_ramped = recovered(60_001);

    assert!(
        just_cleared < half_way,
        "刚出避让份额 {just_cleared:.3} 应低于爬坡中段 {half_way:.3}"
    );
    assert!(
        half_way < fully_ramped,
        "爬坡中段份额 {half_way:.3} 应低于完全恢复 {fully_ramped:.3}"
    );
    assert!(
        fully_ramped > 0.4,
        "完全恢复后应回到与健康池相当的份额，实际 {fully_ramped:.3}"
    );
}

#[test]
fn relative_degradation_does_not_probation_all_pools_when_the_pool_is_globally_bad() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        degrade_error_rate_threshold: 0.5,
        ..AccountsConfig::default()
    };
    let candidates = vec![
        scored_pool(1, 1, 0.9, Some(20_000.0), Some(90_000.0)),
        scored_pool(2, 1, 0.9, Some(20_000.0), Some(90_000.0)),
        scored_pool(3, 1, 0.9, Some(20_000.0), Some(90_000.0)),
    ];
    let baseline = AccountQualityBaseline::from_candidates(&candidates, config.quality_min_samples);

    for candidate in &candidates {
        assert_eq!(
            evaluate_account_degrade_relative(candidate, &baseline, &config, 0),
            None,
            "全体一起变差时不应按绝对红线把池全部打入 probation"
        );
    }
}

#[test]
fn relative_degradation_probation_only_targets_an_outlier_in_the_eligible_pool() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        degrade_error_rate_threshold: 0.5,
        ..AccountsConfig::default()
    };
    let candidates = vec![
        scored_pool(1, 1, 1.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(3, 1, 0.0, Some(200.0), Some(1_000.0)),
    ];
    let baseline = AccountQualityBaseline::from_candidates(&candidates, config.quality_min_samples);

    assert!(matches!(
        evaluate_account_degrade_relative(&candidates[0], &baseline, &config, 0),
        Some(AccountDegradeDecision::Probation { .. })
    ));
    assert_eq!(
        evaluate_account_degrade_relative(&candidates[1], &baseline, &config, 0),
        None
    );
    assert_eq!(
        evaluate_account_degrade_relative(&candidates[2], &baseline, &config, 0),
        None
    );
}

#[test]
fn relative_degradation_uses_a_window_error_rate_baseline() {
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        quality_min_samples: 5,
        degrade_error_rate_threshold: 0.5,
        ..AccountsConfig::default()
    };
    let mut recent_bad = scored_pool(1, 1, 0.0, Some(200.0), Some(1_000.0));
    recent_bad
        .quality
        .as_mut()
        .unwrap()
        .degrade_window_sample_count = 10;
    recent_bad
        .quality
        .as_mut()
        .unwrap()
        .degrade_window_failure_count = 8;
    let mut recent_good = scored_pool(2, 1, 0.0, Some(200.0), Some(1_000.0));
    recent_good
        .quality
        .as_mut()
        .unwrap()
        .degrade_window_sample_count = 10;
    recent_good
        .quality
        .as_mut()
        .unwrap()
        .degrade_window_failure_count = 0;
    let candidates = vec![recent_bad, recent_good];
    let baseline = AccountQualityBaseline::from_candidates(&candidates, config.quality_min_samples);

    assert_eq!(
        baseline.median_error_rate, 0.0,
        "评分仍使用累计 EWMA 失败率基线"
    );
    assert_eq!(
        baseline.median_window_error_rate, 0.4,
        "probation 使用窗口失败率基线"
    );
    assert!(
        evaluate_account_degrade_relative(&candidates[0], &baseline, &config, 0).is_none(),
        "窗口失败率与同 cohort 中位数一致时不得 probation"
    );
}

#[test]
fn relative_degradation_uses_the_full_path_model_eligible_cohort() {
    // probation 的基线不能只看最优先级层：同一路径/模型下的整个可派发
    // 账号池共同变差时，任何单个账号都不应因固定绝对红线被摘除。
    let config = AccountsConfig {
        quality_aware_scheduling_enabled: true,
        degrade_error_rate_threshold: 0.5,
        ..AccountsConfig::default()
    };
    let candidates = vec![
        scored_pool(1, 1, 1.0, Some(200.0), Some(1_000.0)),
        scored_pool(2, 1, 0.0, Some(200.0), Some(1_000.0)),
        scored_pool(3, 5, 0.9, Some(20_000.0), Some(90_000.0)),
    ];
    let baseline = AccountQualityBaseline::from_candidates(&candidates, config.quality_min_samples);

    assert_eq!(
        baseline.median_error_rate, 0.9,
        "质量基线必须覆盖同一路径/模型的整个准入候选池"
    );
    assert_eq!(
        evaluate_account_degrade_relative(&candidates[0], &baseline, &config, 0),
        None,
        "全 cohort 已整体劣化时不能仅因最优层账号达到绝对红线而 probation"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_all_pools_sustained_502_recovers_without_long_blackout() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let pool_a_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
        20,
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
        fake_external_success_body("pool-a-recovered"),
    )
    .await;
    let pool_b_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
        20,
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
        fake_external_success_body("pool-b-recovered"),
    )
    .await;
    let pool_c_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
        20,
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
        fake_external_success_body("pool-c-recovered"),
    )
    .await;
    let pool_a = create_messages_pool_with_concurrency(
        &postgres,
        "sustained-all-primary",
        1,
        &pool_a_server.base_url,
        64,
    )
    .await;
    let pool_b = create_messages_pool_with_concurrency(
        &postgres,
        "sustained-all-secondary",
        10,
        &pool_b_server.base_url,
        64,
    )
    .await;
    let pool_c = create_messages_pool_with_concurrency(
        &postgres,
        "sustained-all-tertiary",
        20,
        &pool_c_server.base_url,
        64,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 192,
        retry_max_attempts: 3,
        retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_count: 0,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    };

    for index in 0..20 {
        let mut route = test_route("claude-sonnet-4-6");
        route.ctx.request_id = format!("req_sustained_all_fail_{index}");
        route.ctx.error_id = format!("err_sustained_all_fail_{index}");
        replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));
        let outcome = timeout(
            Duration::from_secs(3),
            manager.forward_with_failover_result(config.clone(), route),
        )
        .await
        .expect("sustained all-pool failure request should finish");
        assert!(
            matches!(outcome, AccountForwardOutcome::FinalError(_)),
            "all pools still failing should produce bounded final errors"
        );
    }
    assert_eq!(pool_a_server.snapshot(), 20);
    assert_eq!(pool_b_server.snapshot(), 20);
    assert_eq!(pool_c_server.snapshot(), 20);

    for pool in [&pool_a, &pool_b, &pool_c] {
        let runtime = manager
            .load_pool_runtime_snapshot(pool.id, &[])
            .await
            .expect("read runtime after sustained all-pool failure");
        assert_eq!(
            runtime.pool_cooldown_remaining_secs, 0,
            "sustained ordinary failures must not create long pool cooldown for {}",
            pool.name
        );
        assert!(
            runtime.transient_failure_streak >= 20,
            "sustained ordinary failures should accumulate soft evidence for {}",
            pool.name
        );
    }

    let mut recovered_route = test_route("claude-sonnet-4-6");
    recovered_route.ctx.request_id = "req_sustained_all_recovered".to_string();
    recovered_route.ctx.error_id = "err_sustained_all_recovered".to_string();
    replace_test_route_budget(
        &mut recovered_route,
        Arc::new(InferenceAttemptBudget::new(4)),
    );
    let recovered = timeout(
        Duration::from_millis(750),
        manager.forward_with_failover_result(config, recovered_route),
    )
    .await
    .expect("recovered pools should be callable without waiting for long cooldown");
    match recovered {
        AccountForwardOutcome::Response(response) => {
            assert_eq!(response.status(), StatusCode::OK);
        }
        AccountForwardOutcome::FinalError(error) => {
            panic!("recovered sustained-failure pools should not remain blacked out: {error:?}")
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[test]
fn account_auto_disable_window_has_own_default() {
    let config = AccountsConfig::default();

    assert_eq!(config.auto_disable_window_secs, 60);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn account_high_concurrency_network_turbulence_transfers_to_healthy_pools() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let primary_base_url = unused_loopback_base_url().await;
    let secondary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-secondary-network-ok"),
    )
    .await;
    let tertiary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-tertiary-network-ok"),
    )
    .await;
    let primary_pool = create_messages_pool_with_concurrency(
        &postgres,
        "network-turbulence-primary",
        1,
        &primary_base_url,
        128,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "network-turbulence-secondary",
        10,
        &secondary.base_url,
        128,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "network-turbulence-tertiary",
        20,
        &tertiary.base_url,
        128,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 384,
        retry_max_attempts: 3,
        retry_on_network_error: true,
        same_pool_retry_count: 0,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    };

    let run_batch = |batch: &'static str| {
        let manager = manager.clone();
        let config = config.clone();
        async move {
            futures::future::join_all((0..64).map(|index| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    let mut route = test_route("claude-sonnet-4-6");
                    route.ctx.request_id = format!("req_{batch}_{index}");
                    route.ctx.error_id = format!("err_{batch}_{index}");
                    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));
                    timeout(
                        Duration::from_secs(5),
                        manager.forward_with_failover_result(config, route),
                    )
                    .await
                    .expect("network turbulence request should finish")
                }
            }))
            .await
        }
    };

    for outcome in run_batch("network_turbulence_wave1").await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("healthy pools should absorb network failures: {error:?}")
            }
        }
    }
    let runtime = manager
        .load_pool_runtime_snapshot(primary_pool.id, &[])
        .await
        .expect("read primary runtime after network wave");
    assert_eq!(
        runtime.pool_cooldown_remaining_secs, 0,
        "connection-level turbulence must not hard-cool the primary pool"
    );
    assert!(
        runtime.transient_failure_streak > 0,
        "network failures should leave soft health evidence"
    );
    let first_streak = runtime.transient_failure_streak;

    tokio::time::sleep(Duration::from_millis(150)).await;

    for outcome in run_batch("network_turbulence_wave2").await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("subsequent traffic should stay on healthy pools: {error:?}")
            }
        }
    }
    let after_second = manager
        .load_pool_runtime_snapshot(primary_pool.id, &[])
        .await
        .expect("read primary runtime after second network wave");
    assert!(
        after_second.transient_failure_streak <= first_streak.saturating_add(2),
        "soft penalty should stop repeated high-concurrency traffic from pounding the bad network pool"
    );
    assert!(
        secondary.snapshot().saturating_add(tertiary.snapshot()) >= 120,
        "healthy backup pools should carry sustained network turbulence traffic"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn account_high_concurrency_random_mixed_status_turbulence_transfers_to_healthy_pools() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let primary = TurbulentExternalMessagesFakeServer::start(
        10_000,
        85,
        0x5eed_2026,
        vec![
            (StatusCode::UNAUTHORIZED, "invalid token"),
            (StatusCode::PAYMENT_REQUIRED, "no credit available"),
            (StatusCode::FORBIDDEN, "security precaution"),
            (StatusCode::TOO_MANY_REQUESTS, "rate limit"),
            (StatusCode::BAD_GATEWAY, "temporary upstream failure"),
            (
                StatusCode::from_u16(523).expect("523 is a valid HTTP status"),
                "origin unreachable",
            ),
        ],
        fake_external_success_body("primary-rare-ok"),
    )
    .await;
    let secondary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-secondary-ok"),
    )
    .await;
    let tertiary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-tertiary-ok"),
    )
    .await;
    let primary_pool = create_messages_pool_with_concurrency(
        &postgres,
        "random-mixed-primary",
        1,
        &primary.base_url,
        256,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "random-mixed-secondary",
        10,
        &secondary.base_url,
        256,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "random-mixed-tertiary",
        20,
        &tertiary.base_url,
        256,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 512,
        retry_max_attempts: 4,
        same_pool_retry_count: 0,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    };

    let run_batch = |batch: &'static str, size: usize| {
        let manager = manager.clone();
        let config = config.clone();
        async move {
            futures::future::join_all((0..size).map(|index| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    let mut route = test_route("claude-sonnet-4-6");
                    route.ctx.request_id = format!("req_{batch}_{index}");
                    route.ctx.error_id = format!("err_{batch}_{index}");
                    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(5)));
                    timeout(
                        Duration::from_secs(5),
                        manager.forward_with_failover_result(config, route),
                    )
                    .await
                    .expect("random mixed turbulence request should finish")
                }
            }))
            .await
        }
    };

    for outcome in run_batch("random_mixed_wave1", 128).await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("healthy accounts should absorb mixed temporary failures: {error:?}")
            }
        }
    }
    let (primary_wave1_hits, primary_wave1_failures) = primary.snapshot();
    // 主池拿到多少请求取决于调度速度：第一次失败写入 Redis 后，软惩罚（streak × penalty）
    // 就把它排到备用池之后，所以快机器上第一波可打满 128 次，CI 上见过只有 13 次。这里只断言
    // 与调度无关的部分：起初它优先级最高、确定性序列第 1 次必失败，所以至少有 1 次失败；
    // 命中足够多时再检查"持续失败"（前 9 次全失败）和"夹着成功"（第 10 次成功）。
    assert!(
        primary_wave1_failures >= 1,
        "the turbulent primary must be exercised in the first wave, got {primary_wave1_hits} hits / {primary_wave1_failures} failures"
    );
    if primary_wave1_hits >= 9 {
        assert!(
            primary_wave1_failures >= 9,
            "the first nine deterministic hits all fail, got {primary_wave1_hits} hits / {primary_wave1_failures} failures"
        );
    }
    if primary_wave1_hits >= 10 {
        assert!(
            primary_wave1_failures < primary_wave1_hits,
            "the deterministic sequence succeeds on hit 10, got {primary_wave1_hits} hits / {primary_wave1_failures} failures"
        );
    }
    let runtime = manager
        .load_pool_runtime_snapshot(primary_pool.id, &[])
        .await
        .expect("read primary runtime after random mixed wave");
    assert_eq!(
        runtime.pool_cooldown_remaining_secs, 0,
        "mixed 401/402/403/429/5xx turbulence must not hard-cool the primary pool"
    );
    assert!(
        runtime.transient_failure_streak >= primary_wave1_failures as u32,
        "mixed turbulence should accumulate soft evidence instead of being erased by rare successes"
    );

    tokio::time::sleep(Duration::from_millis(150)).await;

    for outcome in run_batch("random_mixed_wave2", 128).await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!(
                    "next traffic wave should stay on healthy pools while the primary is turbulent: {error:?}"
                )
            }
        }
    }
    let (primary_total_hits, _) = primary.snapshot();
    let primary_wave2_hits = primary_total_hits.saturating_sub(primary_wave1_hits);
    assert!(
        primary_wave2_hits <= 4,
        "soft health penalty should prevent a turbulent priority-1 pool from reclaiming sustained traffic; got {primary_wave2_hits} extra hits"
    );
    assert!(
        secondary.snapshot().saturating_add(tertiary.snapshot()) >= 220,
        "healthy backup pools should carry most successful traffic under sustained mixed turbulence"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn account_high_concurrency_sustained_primary_502_transfers_to_backup_without_cooldown() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing_primary = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    let healthy_secondary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-secondary-ok"),
    )
    .await;
    let healthy_tertiary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-tertiary-ok"),
    )
    .await;
    let primary = create_messages_pool_with_concurrency(
        &postgres,
        "concurrent-sustained-primary",
        1,
        &failing_primary.base_url,
        128,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "concurrent-sustained-secondary",
        10,
        &healthy_secondary.base_url,
        128,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "concurrent-sustained-tertiary",
        20,
        &healthy_tertiary.base_url,
        128,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 384,
        retry_max_attempts: 3,
        retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_count: 0,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    };

    let run_batch = |batch: &'static str| {
        let manager = manager.clone();
        let config = config.clone();
        async move {
            futures::future::join_all((0..64).map(|index| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    let mut route = test_route("claude-sonnet-4-6");
                    route.ctx.request_id = format!("req_{batch}_{index}");
                    route.ctx.error_id = format!("err_{batch}_{index}");
                    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));
                    timeout(
                        Duration::from_secs(5),
                        manager.forward_with_failover_result(config, route),
                    )
                    .await
                    .expect("concurrent request should finish")
                }
            }))
            .await
        }
    };

    for outcome in run_batch("concurrent_sustained_wave1").await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("healthy backup should absorb concurrent primary failures: {error:?}")
            }
        }
    }
    let primary_after_first_wave = failing_primary.snapshot();
    assert!(
        primary_after_first_wave > 0,
        "first wave must actually hit the failing priority-1 pool"
    );
    let runtime = manager
        .load_pool_runtime_snapshot(primary.id, &[])
        .await
        .expect("read primary runtime after high-concurrency wave");
    assert_eq!(
        runtime.pool_cooldown_remaining_secs, 0,
        "high-concurrency 502 wave must not hard-cool the primary pool"
    );
    assert!(
        runtime.transient_failure_streak > 0,
        "high-concurrency 502 wave should leave a soft health penalty"
    );

    tokio::time::sleep(Duration::from_millis(150)).await;

    for outcome in run_batch("concurrent_sustained_wave2").await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("healthy backup should keep absorbing traffic after soft penalty: {error:?}")
            }
        }
    }
    let primary_second_wave_hits = failing_primary
        .snapshot()
        .saturating_sub(primary_after_first_wave);
    assert!(
        primary_second_wave_hits <= 2,
        "soft penalty should prevent the failing priority-1 pool from monopolizing the next high-concurrency wave; got {primary_second_wave_hits} extra hits"
    );
    assert_eq!(
        healthy_secondary
            .snapshot()
            .saturating_add(healthy_tertiary.snapshot()),
        128,
        "healthy backup pools should receive every successful request"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn account_mock_error_matrix_limits_repeated_failures_and_preserves_recovery() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let sustained_bad = PatternExternalMessagesFakeServer::always_fail(
        StatusCode::BAD_GATEWAY,
        "temporary upstream failure",
    )
    .await;
    let intermittent = PatternExternalMessagesFakeServer::intermittent(
        35,
        0x9bad_f00d,
        vec![
            (StatusCode::TOO_MANY_REQUESTS, "rate limit"),
            (StatusCode::FORBIDDEN, "security precaution"),
            (
                StatusCode::from_u16(523).expect("523 is a valid HTTP status"),
                "origin unreachable",
            ),
        ],
        "intermittent-ok",
    )
    .await;
    let healthy_secondary =
        PatternExternalMessagesFakeServer::always_success("healthy-secondary-ok").await;
    let healthy_tertiary =
        PatternExternalMessagesFakeServer::always_success("healthy-tertiary-ok").await;

    let sustained_pool = create_messages_pool_with_concurrency(
        &postgres,
        "matrix-sustained-502-primary",
        1,
        &sustained_bad.base_url,
        128,
    )
    .await;
    let intermittent_pool = create_messages_pool_with_concurrency(
        &postgres,
        "matrix-intermittent-mixed-secondary",
        10,
        &intermittent.base_url,
        128,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "matrix-healthy-tertiary",
        20,
        &healthy_secondary.base_url,
        128,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "matrix-healthy-quaternary",
        40,
        &healthy_tertiary.base_url,
        128,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 512,
        retry_max_attempts: 4,
        retry_status_codes: vec![403, 408, 425, 429, 500, 502, 503, 504, 523],
        same_pool_retry_count: 3,
        same_pool_retry_status_codes: vec![429, 500, 502, 503, 504, 523],
        same_pool_retry_delay_ms: 1,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    };

    let run_wave = |wave: &'static str, size: usize| {
        let manager = manager.clone();
        let config = config.clone();
        async move {
            futures::future::join_all((0..size).map(|index| {
                let manager = manager.clone();
                let config = config.clone();
                async move {
                    let mut route = test_route("claude-sonnet-4-6");
                    route.ctx.request_id = format!("req_mock_matrix_{wave}_{index}");
                    route.ctx.error_id = format!("err_mock_matrix_{wave}_{index}");
                    replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(6)));
                    timeout(
                        Duration::from_secs(5),
                        manager.forward_with_failover_result(config, route),
                    )
                    .await
                    .expect("mock matrix request should finish")
                }
            }))
            .await
        }
    };

    for outcome in run_wave("warmup", 32).await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("healthy pools should absorb warmup failures: {error:?}")
            }
        }
    }
    let (sustained_wave1_hits, sustained_wave1_failures) = sustained_bad.snapshot();
    let (intermittent_wave1_hits, intermittent_wave1_failures) = intermittent.snapshot();
    assert!(
        sustained_wave1_hits > 0 && sustained_wave1_failures == sustained_wave1_hits,
        "sustained failing pool must be exercised in first wave"
    );
    assert!(
        intermittent_wave1_hits > 0,
        "intermittent pool must be exercised in first wave"
    );

    let sustained_runtime = manager
        .load_pool_runtime_snapshot(sustained_pool.id, &[])
        .await
        .expect("read sustained pool runtime");
    assert_eq!(sustained_runtime.pool_cooldown_remaining_secs, 0);
    assert!(
        sustained_runtime.transient_failure_streak >= sustained_wave1_failures as u32,
        "sustained failures should leave soft scheduling evidence"
    );

    let intermittent_runtime = manager
        .load_pool_runtime_snapshot(intermittent_pool.id, &[])
        .await
        .expect("read intermittent pool runtime");
    assert_eq!(intermittent_runtime.pool_cooldown_remaining_secs, 0);
    assert!(
        intermittent_runtime.transient_failure_streak >= intermittent_wave1_failures as u32,
        "intermittent failures should leave soft scheduling evidence without hard blackout"
    );
    let healthy_wave1_hits = healthy_secondary
        .snapshot()
        .0
        .saturating_add(healthy_tertiary.snapshot().0);

    tokio::time::sleep(Duration::from_millis(150)).await;

    for outcome in run_wave("sustained", 128).await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("healthy pools should absorb sustained mixed failures: {error:?}")
            }
        }
    }
    let (sustained_total_hits, _) = sustained_bad.snapshot();
    let (intermittent_total_hits, _) = intermittent.snapshot();
    let healthy_total_hits = healthy_secondary
        .snapshot()
        .0
        .saturating_add(healthy_tertiary.snapshot().0);
    let sustained_wave2_hits = sustained_total_hits.saturating_sub(sustained_wave1_hits);
    let intermittent_wave2_hits = intermittent_total_hits.saturating_sub(intermittent_wave1_hits);
    let healthy_wave2_hits = healthy_total_hits.saturating_sub(healthy_wave1_hits);
    let bad_wave2_hits = sustained_wave2_hits.saturating_add(intermittent_wave2_hits);
    assert!(
        sustained_wave2_hits <= 4,
        "soft penalty plus one same-pool cap should stop repeated hits on sustained bad pool; got {sustained_wave2_hits}"
    );
    assert!(
        intermittent_wave2_hits <= 32,
        "intermittent error pool should lose most of the next high-concurrency wave; got {intermittent_wave2_hits}"
    );
    assert!(
        healthy_secondary
            .snapshot()
            .0
            .saturating_add(healthy_tertiary.snapshot().0)
            > bad_wave2_hits,
        "healthy pools should receive more traffic than failing pools after failures are observed; healthy_wave2_hits={healthy_wave2_hits}, bad_wave2_hits={bad_wave2_hits}"
    );

    for outcome in run_wave("recovery", 16).await {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!(
                    "normal low-concurrency traffic should keep succeeding after burst: {error:?}"
                )
            }
        }
    }

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_mock_sporadic_failures_recover_without_long_blackout() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let sporadic_primary = PatternExternalMessagesFakeServer::fail_first(
        2,
        StatusCode::BAD_GATEWAY,
        "temporary upstream failure",
        "sporadic-primary-recovered",
    )
    .await;
    let healthy_backup =
        PatternExternalMessagesFakeServer::always_success("sporadic-backup-ok").await;
    let primary_pool = create_messages_pool_with_concurrency(
        &postgres,
        "sporadic-primary",
        1,
        &sporadic_primary.base_url,
        32,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "sporadic-backup",
        10,
        &healthy_backup.base_url,
        32,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 64,
        retry_max_attempts: 2,
        retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_count: 3,
        same_pool_retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_delay_ms: 1,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    };

    for index in 0..4 {
        let mut route = test_route("claude-sonnet-4-6");
        route.ctx.request_id = format!("req_mock_sporadic_{index}");
        route.ctx.error_id = format!("err_mock_sporadic_{index}");
        replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));
        let outcome = timeout(
            Duration::from_secs(3),
            manager.forward_with_failover_result(config.clone(), route),
        )
        .await
        .expect("sporadic request should finish");
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("backup should absorb sporadic failures: {error:?}")
            }
        }
    }

    let (primary_hits, primary_failures) = sporadic_primary.snapshot();
    assert_eq!(
        primary_failures, 2,
        "mock primary should fail only the configured sporadic attempts"
    );
    assert!(
        primary_hits >= 2,
        "primary should be exercised before being temporarily deprioritized"
    );
    let runtime = manager
        .load_pool_runtime_snapshot(primary_pool.id, &[])
        .await
        .expect("read sporadic primary runtime");
    assert_eq!(
        runtime.pool_cooldown_remaining_secs, 0,
        "sporadic 502 must not hard-blackout the recovered pool"
    );
    assert!(
        healthy_backup.snapshot().0 >= 1,
        "backup should absorb at least one failed primary request"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_one_wave_account_capacity_and_quota_errors_soft_recover() {
    for (case, status, message) in [
        ("auth_401", StatusCode::UNAUTHORIZED, "invalid token"),
        (
            "security_403",
            StatusCode::FORBIDDEN,
            "account locked temporarily",
        ),
        (
            "quota_402",
            StatusCode::PAYMENT_REQUIRED,
            "no credit available",
        ),
        ("rate_429", StatusCode::TOO_MANY_REQUESTS, "rate limit"),
    ] {
        let Some((manager, postgres)) = test_account_manager().await else {
            return;
        };
        let first_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
            1,
            status,
            fake_external_error_body(message),
            fake_external_success_body(&format!("{case}-first-recovered")),
        )
        .await;
        let second_server = FlakyExternalMessagesFakeServer::start_failures_then_success(
            1,
            status,
            fake_external_error_body(message),
            fake_external_success_body(&format!("{case}-second-recovered")),
        )
        .await;
        let first_pool = create_messages_pool_with_concurrency(
            &postgres,
            &format!("{case}-primary"),
            1,
            &first_server.base_url,
            32,
        )
        .await;
        let second_pool = create_messages_pool_with_concurrency(
            &postgres,
            &format!("{case}-secondary"),
            10,
            &second_server.base_url,
            32,
        )
        .await;

        let config = AccountsConfig {
            enabled: true,
            global_max_concurrent_requests: 64,
            retry_max_attempts: 2,
            retry_status_codes: vec![status.as_u16()],
            same_pool_retry_count: 0,
            rate_limit_cooldown_secs: 30,
            protocol_error_cooldown_secs: 30,
            transient_failure_priority_penalty: 20,

            ..AccountsConfig::default()
        };

        let mut first_route = test_route("claude-sonnet-4-6");
        first_route.ctx.request_id = format!("req_one_wave_{case}_first");
        first_route.ctx.error_id = format!("err_one_wave_{case}_first");
        replace_test_route_budget(&mut first_route, Arc::new(InferenceAttemptBudget::new(4)));
        let first = timeout(
            Duration::from_secs(3),
            manager.forward_with_failover_result(config.clone(), first_route),
        )
        .await
        .expect("first account/capacity/quota wave should finish");
        assert!(
            matches!(first, AccountForwardOutcome::FinalError(_)),
            "{case}: first request can fail when all pools fail once"
        );

        for pool in [&first_pool, &second_pool] {
            let runtime = manager
                .load_pool_runtime_snapshot(pool.id, &[])
                .await
                .expect("read runtime after one account/capacity/quota wave");
            assert_eq!(
                runtime.pool_cooldown_remaining_secs, 0,
                "{case}: one temporary status must not hard-cool pool {}",
                pool.name
            );
            assert_eq!(
                runtime.transient_failure_streak, 1,
                "{case}: one temporary status should only soft-penalize pool {}",
                pool.name
            );
        }

        let mut recovered_route = test_route("claude-sonnet-4-6");
        recovered_route.ctx.request_id = format!("req_one_wave_{case}_recovered");
        recovered_route.ctx.error_id = format!("err_one_wave_{case}_recovered");
        replace_test_route_budget(
            &mut recovered_route,
            Arc::new(InferenceAttemptBudget::new(4)),
        );
        let recovered = timeout(
            Duration::from_millis(750),
            manager.forward_with_failover_result(config, recovered_route),
        )
        .await
        .expect("recovered account/capacity/quota pools must be callable immediately");
        match recovered {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK, "{case}");
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("{case}: recovered temporary pools should not remain blacked out: {error:?}")
            }
        }

        postgres.drop_test_schema().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_repeated_soft_failures_never_create_pool_cooldown() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    let pool =
        create_messages_pool(&postgres, "repeated-soft-cooldown", 1, &failing.base_url).await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 4,
        retry_max_attempts: 1,
        retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_count: 0,
        server_error_cooldown_secs: 1,
        ..AccountsConfig::default()
    };

    for index in 0..3 {
        let mut route = test_route("claude-sonnet-4-6");
        route.ctx.request_id = format!("req_repeated_soft_cooldown_{index}");
        route.ctx.error_id = format!("err_repeated_soft_cooldown_{index}");
        replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(2)));
        let outcome = timeout(
            Duration::from_secs(3),
            manager.forward_with_failover_result(config.clone(), route),
        )
        .await
        .expect("repeated failing request should finish");
        assert!(
            matches!(outcome, AccountForwardOutcome::FinalError(_)),
            "single failing pool should return bounded final errors"
        );
    }
    assert_eq!(failing.snapshot(), 3);

    let runtime = manager
        .load_pool_runtime_snapshot(pool.id, &[])
        .await
        .expect("read runtime after repeated soft failures");
    assert_eq!(
        runtime.pool_cooldown_remaining_secs, 0,
        "普通瞬态失败不能升级成池级硬冷却"
    );
    assert_eq!(runtime.pool_cooldown_reason.as_deref(), None);
    assert_eq!(runtime.transient_failure_streak, 3);

    let mut blocked_route = test_route("claude-sonnet-4-6");
    blocked_route.ctx.request_id = "req_repeated_soft_cooldown_blocked".to_string();
    blocked_route.ctx.error_id = "err_repeated_soft_cooldown_blocked".to_string();
    replace_test_route_budget(&mut blocked_route, Arc::new(InferenceAttemptBudget::new(2)));
    let attempted_again = timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config, blocked_route),
    )
    .await
    .expect("request after repeated soft failures should finish");
    assert!(
        matches!(attempted_again, AccountForwardOutcome::FinalError(_)),
        "the fake upstream still fails, but must be attempted instead of blocked by cooldown"
    );
    assert_eq!(
        failing.snapshot(),
        4,
        "ordinary transient failure must not prevent the next request from reaching the pool"
    );

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_transient_failure_penalty_moves_sustained_traffic_to_healthy_backup() {
    let Some((manager, postgres)) = test_account_manager().await else {
        return;
    };
    let failing_primary = ExternalMessagesFakeServer::start(
        StatusCode::BAD_GATEWAY,
        fake_external_error_body("temporary upstream failure"),
    )
    .await;
    let healthy_secondary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-secondary-ok"),
    )
    .await;
    let healthy_tertiary = ExternalMessagesFakeServer::start(
        StatusCode::OK,
        fake_external_success_body("healthy-tertiary-ok"),
    )
    .await;
    let primary = create_messages_pool_with_concurrency(
        &postgres,
        "transient-priority-primary",
        1,
        &failing_primary.base_url,
        64,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "transient-priority-secondary",
        10,
        &healthy_secondary.base_url,
        64,
    )
    .await;
    create_messages_pool_with_concurrency(
        &postgres,
        "transient-priority-tertiary",
        20,
        &healthy_tertiary.base_url,
        64,
    )
    .await;

    let config = AccountsConfig {
        enabled: true,
        global_max_concurrent_requests: 128,
        retry_max_attempts: 3,
        retry_status_codes: vec![StatusCode::BAD_GATEWAY.as_u16()],
        same_pool_retry_count: 0,
        server_error_cooldown_secs: 1,
        transient_failure_priority_penalty: 20,

        ..AccountsConfig::default()
    };

    let mut first_route = test_route("claude-sonnet-4-6");
    first_route.ctx.request_id = "req_transient_priority_first".to_string();
    first_route.ctx.error_id = "err_transient_priority_first".to_string();
    replace_test_route_budget(&mut first_route, Arc::new(InferenceAttemptBudget::new(4)));
    let response = match timeout(
        Duration::from_secs(3),
        manager.forward_with_failover_result(config.clone(), first_route),
    )
    .await
    .expect("first failover request should finish")
    {
        AccountForwardOutcome::Response(response) => response,
        AccountForwardOutcome::FinalError(error) => {
            panic!("primary 502 should fail over to a healthy backup: {error:?}")
        }
    };
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(failing_primary.snapshot(), 1);
    assert_eq!(healthy_secondary.snapshot(), 1);
    assert_eq!(healthy_tertiary.snapshot(), 0);

    let runtime_after_failure = manager
        .load_pool_runtime_snapshot(primary.id, &[])
        .await
        .expect("read primary runtime after failure");
    assert_eq!(runtime_after_failure.transient_failure_streak, 1);
    assert!(
        runtime_after_failure.transient_failure_ttl.is_some(),
        "primary transient failure window should remain after the failed send"
    );

    tokio::time::sleep(Duration::from_millis(1_250)).await;

    let statuses = manager.status(&config).await.expect("read account status");
    let primary_status = statuses
        .iter()
        .find(|status| status.account.id == primary.id)
        .expect("primary status");
    assert_eq!(primary_status.transient_failure_streak, 1);
    assert!(
        primary_status.transient_failure_ttl_secs > 0,
        "status should expose the remaining transient failure window"
    );

    for index in 0..5 {
        let mut route = test_route("claude-sonnet-4-6");
        route.ctx.request_id = format!("req_transient_priority_seq_{index}");
        route.ctx.error_id = format!("err_transient_priority_seq_{index}");
        replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));
        let response = match timeout(
            Duration::from_secs(3),
            manager.forward_with_failover_result(config.clone(), route),
        )
        .await
        .expect("sequential backup request should finish")
        {
            AccountForwardOutcome::Response(response) => response,
            AccountForwardOutcome::FinalError(error) => {
                panic!("sequential traffic should stay on a healthy backup: {error:?}")
            }
        };
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(
        failing_primary.snapshot(),
        1,
        "primary must not be retried immediately after its short cooldown expires"
    );
    assert_eq!(healthy_secondary.snapshot(), 6);

    let concurrent = futures::future::join_all((0..24).map(|index| {
        let manager = manager.clone();
        let config = config.clone();
        async move {
            let mut route = test_route("claude-sonnet-4-6");
            route.ctx.request_id = format!("req_transient_priority_concurrent_{index}");
            route.ctx.error_id = format!("err_transient_priority_concurrent_{index}");
            replace_test_route_budget(&mut route, Arc::new(InferenceAttemptBudget::new(4)));
            timeout(
                Duration::from_secs(3),
                manager.forward_with_failover_result(config, route),
            )
            .await
            .expect("concurrent backup request should finish")
        }
    }))
    .await;
    for outcome in concurrent {
        match outcome {
            AccountForwardOutcome::Response(response) => {
                assert_eq!(response.status(), StatusCode::OK);
            }
            AccountForwardOutcome::FinalError(error) => {
                panic!("concurrent traffic should stay on healthy backup pools: {error:?}")
            }
        }
    }
    assert_eq!(
        failing_primary.snapshot(),
        1,
        "concurrent traffic must not be trapped by the failed priority-1 pool"
    );
    assert_eq!(
        healthy_secondary.snapshot(),
        30,
        "healthy priority-10 backup should carry the redirected traffic"
    );
    assert_eq!(healthy_tertiary.snapshot(), 0);

    let cleared = manager
        .clear_pool_cooldowns(primary.id)
        .await
        .expect("clear primary cooldowns and transient failure window");
    assert!(
        cleared >= 1,
        "clear cooldown should also remove the transient failure window"
    );
    let selected_after_clear = manager
        .select_pool_for_route(&HashSet::new(), &config, &test_route("claude-sonnet-4-6"))
        .await
        .selected_pool
        .expect("primary should be eligible again after manual clear");
    assert_eq!(selected_after_clear.id, primary.id);

    postgres.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cooldown_markers_give_up_on_a_stalled_redis_instead_of_holding_the_failover() {
    let Some(postgres_config) = test_postgres_config() else {
        eprintln!("跳过外部备用池集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let Some(mut redis_config) = test_redis_config() else {
        eprintln!("跳过外部备用池集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
        return;
    };
    let upstream_url = redis_config.redis.url.clone().unwrap();
    let upstream = url::Url::parse(&upstream_url).unwrap();
    let upstream_addr = format!(
        "{}:{}",
        upstream.host_str().unwrap_or("127.0.0.1"),
        upstream.port().unwrap_or(6379)
    );
    let (relay_url, stalled) = spawn_stalling_redis_relay(upstream_addr).await;
    redis_config.redis.url = Some(relay_url);

    let postgres = Arc::new(PostgresStore::connect_test(&postgres_config).await.unwrap());
    let redis = Arc::new(RedisStore::connect(&redis_config).await.unwrap());
    let manager = DispatchManager::new(postgres.clone(), redis);
    let pool = postgres
        .create_account(create_pool_request("stalled-redis-cooldown", 1, true))
        .await
        .unwrap();

    // Sanity: through a healthy relay the markers land.
    manager
        .mark_pool_cooldown(pool.id, Duration::from_secs(30), "rate_limit".to_string())
        .await;
    let snapshot = manager
        .load_pool_runtime_snapshot(pool.id, &[])
        .await
        .unwrap();
    assert!(
        snapshot.pool_cooldown_remaining_secs > 0,
        "healthy Redis must record the cooldown"
    );

    stalled.store(true, Ordering::Relaxed);
    let models = vec![
        "claude-sonnet-4-6".to_string(),
        "claude-opus-4-6".to_string(),
        "claude-haiku-4-5".to_string(),
    ];
    let started = Instant::now();
    manager
        .mark_pool_cooldown(pool.id, Duration::from_secs(30), "rate_limit".to_string())
        .await;
    let pool_elapsed = started.elapsed();
    let started = Instant::now();
    manager
        .mark_pool_model_cooldowns(
            pool.id,
            Duration::from_secs(30),
            "model_unavailable".to_string(),
            &models,
        )
        .await;
    let models_elapsed = started.elapsed();

    // Each marker is one bounded attempt; the model list shares a single deadline rather than
    // paying the timeout once per model. Generous upper bounds: the point is "returns", not
    // "returns in exactly 500 ms".
    assert!(
        pool_elapsed >= ACCOUNT_COOLDOWN_REDIS_TIMEOUT && pool_elapsed < Duration::from_secs(3),
        "pool cooldown must return after the Redis timeout: {pool_elapsed:?}"
    );
    assert!(
        models_elapsed >= ACCOUNT_COOLDOWN_REDIS_TIMEOUT && models_elapsed < Duration::from_secs(3),
        "model cooldowns must share one Redis deadline for the whole list: {models_elapsed:?}"
    );

    postgres.drop_test_schema().await.unwrap();
}
