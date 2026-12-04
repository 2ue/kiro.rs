//! 调度职责：selection。

use super::*;
use crate::models::support::{
    account_model_filter_allows_for_platform, normalize_account_support_candidates_for_platform,
    route_model_rule_allows_for_platform,
};

fn load_score(in_flight: u32, max: u32) -> u64 {
    let max = max.max(1) as u64;
    ((in_flight as u64) * 1_000_000) / max
}

/// 一个参与调度选择的账号候选。
///
/// 携带调度所需的全部运行态信号，使 [`select_account_candidate`] 保持
/// **纯函数**——这是高并发分布测试可行的前提（见测试维度设计文档）。
#[derive(Debug, Clone)]
pub(super) struct AccountCandidate {
    pub(super) pool: Account,
    pub(super) in_flight: u32,
    pub(super) transient_failure_streak: u32,
    /// 被动质量采样状态；`None` 表示无数据，按中性值处理。
    pub(super) quality: Option<AccountQualityState>,
}

/// 质量感知评分所需的、跨候选集共享的归一化基准。
///
/// 首字与耗时必须**相对于同批候选的中位数**归一化，而不是用绝对毫秒阈值：
/// 不同账号跑的模型不同，绝对延迟没有可比性——用绝对阈值会系统性地偏袒
/// 跑小模型的账号。同时这也是"全体劣化时不降级任何人"的实现基础。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AccountQualityBaseline {
    median_ttft_ms: Option<f64>,
    median_latency_ms: Option<f64>,
    pub(super) median_error_rate: f64,
    pub(super) median_window_error_rate: f64,
}

impl AccountQualityBaseline {
    pub(super) fn from_candidates(candidates: &[AccountCandidate], min_samples: u64) -> Self {
        fn qualified(
            candidate: &AccountCandidate,
            min_samples: u64,
        ) -> Option<&AccountQualityState> {
            candidate
                .quality
                .as_ref()
                .filter(|quality| quality.has_enough_samples(min_samples))
        }
        Self {
            median_ttft_ms: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .filter_map(|quality| quality.ttft_ewma_ms),
            ),
            median_latency_ms: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .filter_map(|quality| quality.latency_ewma_ms),
            ),
            median_error_rate: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .map(|quality| quality.recent_error_rate),
            )
            .unwrap_or(0.0),
            median_window_error_rate: median_of(
                candidates
                    .iter()
                    .filter_map(|candidate| qualified(candidate, min_samples))
                    .filter(|quality| {
                        quality_degrade_window_sample_count(quality) >= min_samples.max(1)
                    })
                    .map(quality_degrade_window_error_rate),
            )
            .unwrap_or(0.0),
        }
    }
}

fn quality_degrade_window_sample_count(quality: &AccountQualityState) -> u64 {
    if quality.degrade_window_sample_count > 0 {
        quality.degrade_window_sample_count
    } else {
        quality.sample_count
    }
}

fn quality_degrade_window_error_rate(quality: &AccountQualityState) -> f64 {
    if quality.degrade_window_sample_count > 0 {
        (quality.degrade_window_failure_count as f64 / quality.degrade_window_sample_count as f64)
            .clamp(0.0, 1.0)
    } else {
        quality.recent_error_rate.clamp(0.0, 1.0)
    }
}

pub(super) fn median_of(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut values: Vec<f64> = values.filter(|value| value.is_finite()).collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    })
}

/// 相对劣化倍率：`value` 比中位数差多少倍。
///
/// 返回 `0.0` 表示不差于中位数（不罚分）。刻意只惩罚"比同伴差"，
/// 不奖励"比同伴好"——否则全体一起变慢时会有人被无端降权。
pub(super) fn relative_penalty(value: Option<f64>, median: Option<f64>) -> f64 {
    let (Some(value), Some(median)) = (value, median) else {
        return 0.0;
    };
    if !value.is_finite() || !median.is_finite() || median <= 0.0 {
        return 0.0;
    }
    ((value - median) / median).max(0.0)
}

/// 账号调度评分。**分数越低越优先**，与既有 `scheduler_score_with_config` 一致。
///
/// 权重量级设计（见设计文档 §3）：错误率权重远大于延迟权重，
/// 保证"重试/报错多"的判断优先级**高于**首字等延迟曲线——这是用户的明确要求。
///
/// 注意：调用方已按最优先级层过滤，因此层内所有候选的 `effective_priority`
/// 相同，优先级项在比较中是常数。保留该项是为了让分数可直接用于
/// 可观测性展示（管理端要能看出"这个池因为优先级低所以分高"）。
fn account_quality_score(
    candidate: &AccountCandidate,
    baseline: &AccountQualityBaseline,
    config: &AccountsConfig,
    now_ms: i64,
) -> f64 {
    let transient_failure_penalty = config.transient_failure_priority_penalty as f64;
    let effective_priority = candidate.pool.priority.max(0) as f64
        + candidate.transient_failure_streak as f64 * transient_failure_penalty;
    let load = load_score(candidate.in_flight, candidate.pool.max_concurrent_requests) as f64
        / 1_000_000.0;

    let mut score = effective_priority * config.quality_priority_weight.max(0.0)
        + load * config.quality_load_weight.max(0.0);

    // 样本不足的池按中性值处理：不加分也不减分。冷启动时不能因为"没数据"
    // 就把一个池判成差的，否则新加入的账号永远起不来。
    let Some(quality) = candidate
        .quality
        .as_ref()
        .filter(|quality| quality.has_enough_samples(config.quality_min_samples))
    else {
        return score;
    };

    // 失败率：相对中位数惩罚。全体一起坏时中位数同样高，无人被额外降权，
    // 候选集因此不会被清空——这是"降级时保证可用"的核心机制。
    let relative_error =
        (quality.recent_error_rate.clamp(0.0, 1.0) - baseline.median_error_rate).max(0.0);
    score += relative_error * config.quality_error_weight.max(0.0);

    // 首字与总耗时分别归一化后再加权，两者独立生效。
    let ttft_penalty = relative_penalty(quality.ttft_ewma_ms, baseline.median_ttft_ms);
    let latency_penalty = relative_penalty(quality.latency_ewma_ms, baseline.median_latency_ms);
    score += (ttft_penalty + latency_penalty) * config.quality_latency_weight.max(0.0);

    // 临时避让：加一个大额罚分使其排到末尾，但**不从候选集移除**，
    // 保证探测流量仍能到达、账号有机会自证恢复。
    if quality.is_in_probation(now_ms) {
        score += config.quality_probation_weight.max(0.0);
    } else {
        // 恢复爬坡：避让刚结束时仍保留部分罚分并线性衰减，
        // 避免高优先级账号恢复瞬间被重新打满。
        let ramp_ms = (config.recovery_ramp_secs as i64).saturating_mul(1_000);
        let progress = quality.recovery_progress(now_ms, ramp_ms);
        if progress < 1.0 {
            score += (1.0 - progress) * config.quality_probation_weight.max(0.0);
        }
    }

    score
}

/// 一次质量采样后得出的劣化判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccountDegradeDecision {
    /// 不需要改变避让状态。
    #[allow(dead_code)]
    Keep,
    /// 进入（或延长）临时避让。
    Probation {
        until_ms: i64,
        level: u32,
        ttl_secs: u64,
        reset_level: bool,
    },
}

/// Evaluate degradation relative to the current eligible candidate set.
///
/// The candidate set has already passed pool enabled/route/model admission,
/// cooldown, concurrency and runtime-coordinator checks. A single account is
/// therefore compared only with peers that could actually serve this request.
/// If every eligible account degrades together, the median moves with them and
/// no account is probationed solely because of an absolute red line.
pub(super) fn evaluate_account_degrade_relative(
    candidate: &AccountCandidate,
    baseline: &AccountQualityBaseline,
    config: &AccountsConfig,
    now_ms: i64,
) -> Option<AccountDegradeDecision> {
    if !config.quality_aware_scheduling_enabled {
        return None;
    }
    let quality = candidate
        .quality
        .as_ref()
        .filter(|quality| quality.has_enough_samples(config.quality_min_samples))?;
    if quality.is_in_probation(now_ms) {
        return None;
    }
    let window_sample_count = quality_degrade_window_sample_count(quality);
    if window_sample_count < config.quality_min_samples.max(1) {
        return None;
    }
    let window_error_rate = quality_degrade_window_error_rate(quality);
    let relative_error_gap = (window_error_rate - baseline.median_window_error_rate).max(0.0);
    let threshold = config.degrade_error_rate_threshold.clamp(0.0, 1.0);
    if relative_error_gap < threshold {
        return None;
    }

    let base_secs = config.degrade_probation_secs.max(1);
    let max_secs = config.max_probation_secs.max(base_secs);
    let ramp_ms = (config.recovery_ramp_secs as i64).saturating_mul(1_000);
    let fully_recovered = quality.probation_level > 0
        && quality.probation_cleared_at_ms.is_some()
        && quality.recovery_progress(now_ms, ramp_ms) >= 1.0;
    let previous_level = if fully_recovered {
        0
    } else {
        quality.probation_level
    };
    let level = previous_level.saturating_add(1);
    let shift = (level - 1).min(32);
    let backoff_secs = base_secs.saturating_mul(1u64 << shift).min(max_secs);
    let until_ms = now_ms.saturating_add((backoff_secs as i64).saturating_mul(1_000));
    let ttl_secs = backoff_secs
        .saturating_add(config.recovery_ramp_secs)
        .max(config.quality_sample_ttl_secs);

    Some(AccountDegradeDecision::Probation {
        until_ms,
        level,
        ttl_secs,
        reset_level: fully_recovered,
    })
}

/// 判定一次采样后是否需要把池临时降级。**纯函数**，时间由入参注入。
///
/// 这里刻意只看单个池的绝对失败率，不看候选集中位数——采样回调发生在请求
/// 结束时，此时拿不到全局视图。安全性由评分层保证：避让在评分中是一个
/// **常数罚分**，全体一起被避让时相对顺序不变、候选集也不会被清空，
/// 因此"上游整体故障"不会退化成"无池可用"。
///
/// 指数退避：连续第 n 次进入避让，时长为 `probation_secs * 2^(n-1)`，
/// 并被 `max_probation_secs` 封顶。恢复爬坡完整结束后层级显式归零；
/// 质量键在持续有流量时会刷新 TTL，不能依赖自然过期。
#[cfg(test)]
pub(super) fn evaluate_account_degrade(
    quality: &AccountQualityState,
    config: &AccountsConfig,
    now_ms: i64,
) -> AccountDegradeDecision {
    if !config.quality_aware_scheduling_enabled {
        return AccountDegradeDecision::Keep;
    }
    // 样本不足不判定：冷启动时几个失败样本不足以定性一个池。新状态使用
    // 独立的劣化窗口；读取旧格式（没有窗口字段）时回退到总样本数，保持
    // Redis 中已有状态与纯逻辑调用方的向后兼容。
    let window_sample_count = if quality.degrade_window_sample_count > 0 {
        quality.degrade_window_sample_count
    } else {
        quality.sample_count
    };
    if window_sample_count < config.quality_min_samples.max(1) {
        return AccountDegradeDecision::Keep;
    }
    // 已在避让中则不重复延长，否则持续失败会让避让无限续期，
    // 池永远等不到到期后的恢复爬坡窗口。
    if quality.is_in_probation(now_ms) {
        return AccountDegradeDecision::Keep;
    }
    let window_error_rate = if quality.degrade_window_sample_count > 0 {
        (quality.degrade_window_failure_count as f64 / quality.degrade_window_sample_count as f64)
            .clamp(0.0, 1.0)
    } else {
        quality.recent_error_rate
    };
    let threshold = config.degrade_error_rate_threshold.clamp(0.0, 1.0);
    if window_error_rate < threshold {
        return AccountDegradeDecision::Keep;
    }

    // 质量键在持续有流量时会被每次采样刷新 TTL，因此不能只依赖
    // Redis 自然过期来清零避让层级。恢复爬坡完整结束后，下一轮独立
    // 劣化应从第一层重新开始，而不是继承很久以前的指数退避。
    let ramp_ms = (config.recovery_ramp_secs as i64).saturating_mul(1_000);
    let fully_recovered = quality.probation_level > 0
        && quality.probation_cleared_at_ms.is_some()
        && quality.recovery_progress(now_ms, ramp_ms) >= 1.0;
    let previous_level = if fully_recovered {
        0
    } else {
        quality.probation_level
    };
    let level = previous_level.saturating_add(1);
    let base_secs = config.degrade_probation_secs.max(1);
    let max_secs = config.max_probation_secs.max(base_secs);
    // 指数退避，用移位前先夹紧指数避免溢出。
    let shift = (level - 1).min(32);
    let backoff_secs = base_secs.saturating_mul(1u64 << shift).min(max_secs);
    let until_ms = now_ms.saturating_add((backoff_secs as i64).saturating_mul(1_000));
    // 状态 TTL 必须覆盖整个避让窗口加恢复爬坡，否则避让会随状态过期被抹掉。
    let ttl_secs = backoff_secs
        .saturating_add(config.recovery_ramp_secs)
        .max(config.quality_sample_ttl_secs);

    AccountDegradeDecision::Probation {
        until_ms,
        level,
        ttl_secs,
        reset_level: fully_recovered,
    }
}

/// 旧版（纯优先级 + 负载）选择逻辑。
///
/// 主开关关闭时**必须**走这里，保证与变更前行为完全等价。
fn select_account_candidate_legacy(
    mut candidates: Vec<AccountCandidate>,
    config: &AccountsConfig,
) -> Option<Account> {
    let transient_failure_penalty = config.transient_failure_priority_penalty as u64;
    let effective_priority_of = |candidate: &AccountCandidate| -> u64 {
        candidate.pool.priority.max(0) as u64
            + (candidate.transient_failure_streak as u64).saturating_mul(transient_failure_penalty)
    };
    candidates.sort_by(|a, b| {
        let a_load = load_score(a.in_flight, a.pool.max_concurrent_requests);
        let b_load = load_score(b.in_flight, b.pool.max_concurrent_requests);
        effective_priority_of(a)
            .cmp(&effective_priority_of(b))
            .then_with(|| a_load.cmp(&b_load))
            .then_with(|| a.pool.id.cmp(&b.pool.id))
    });
    let (best_priority, best_load) = candidates.first().map(|candidate| {
        (
            effective_priority_of(candidate),
            load_score(candidate.in_flight, candidate.pool.max_concurrent_requests),
        )
    })?;
    let best: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| {
            effective_priority_of(candidate) == best_priority
                && load_score(candidate.in_flight, candidate.pool.max_concurrent_requests)
                    == best_load
        })
        .collect();
    if best.is_empty() {
        return None;
    }
    let idx = fastrand::usize(..best.len());
    best.into_iter().nth(idx).map(|candidate| candidate.pool)
}

pub(super) fn select_account_candidate(
    candidates: Vec<AccountCandidate>,
    config: &AccountsConfig,
    now_ms: i64,
) -> Option<Account> {
    if !config.quality_aware_scheduling_enabled {
        return select_account_candidate_legacy(candidates, config);
    }
    if candidates.is_empty() {
        return None;
    }
    // Quality is passively learned from real requests. During cold start, or
    // after the sample TTL has expired for every candidate, there is no
    // meaningful peer baseline yet. Preserve the pre-quality selector exactly
    // instead of letting Top-K weighted randomness change load balancing.
    let qualified_candidates = candidates
        .iter()
        .filter(|candidate| {
            candidate
                .quality
                .as_ref()
                .is_some_and(|quality| quality.has_enough_samples(config.quality_min_samples))
        })
        .count();
    if qualified_candidates == 0 {
        return select_account_candidate_legacy(candidates, config);
    }

    // 优先级是**硬分层**，不是可被质量分抵消的一项权重。
    // 先取出最优先级层，质量评分只在层内重排——否则 Top-K 加权随机会把
    // 低优先级池提拔到高优先级池之上，破坏用户配置优先级的原意。
    let transient_failure_penalty = config.transient_failure_priority_penalty as u64;
    let effective_priority_of = |candidate: &AccountCandidate| -> u64 {
        candidate.pool.priority.max(0) as u64
            + (candidate.transient_failure_streak as u64).saturating_mul(transient_failure_penalty)
    };
    let best_priority = candidates.iter().map(effective_priority_of).min()?;

    // 探测候选必须在**分层过滤之前**取。
    //
    // 被降级的池通常同时背着既有的瞬态失败连击（`transient_failure_streak`），
    // 而连击会抬高有效优先级、把它挤出最优层——于是它在分层后根本不在候选里，
    // 层内的探测抽样永远抽不到它。这两套降权机制是独立的：
    // 探测流量要救的恰恰是"两者都踩中"的池，否则它拿不到任何样本自证恢复。
    //
    // 只有**真实处于避让期**的池才有探测资格：避让是质量系统主动打的标记，
    // 代表"我降了它，但我想要它回来"；仅有连击而无避让的池不在此列，
    // 那是既有逻辑的判断，不该被这里放行。
    // 关键区分：**用户配置的**低优先级 vs **被失败连击降下去的**低优先级。
    // 前者是用户的明确意图（备用池就该在主池可用时闲着），绝不放行探测流量；
    // 后者是系统自己打的惩罚，正是探测要解救的对象。
    // 判据：把连击惩罚去掉后，它本来是否属于最优层。
    let base_priority_of =
        |candidate: &AccountCandidate| -> u64 { candidate.pool.priority.max(0) as u64 };
    let best_base_priority = candidates.iter().map(base_priority_of).min()?;

    let probe_candidates: Vec<AccountCandidate> = candidates
        .iter()
        .filter(|candidate| {
            effective_priority_of(candidate) != best_priority
                && base_priority_of(candidate) == best_base_priority
                && candidate
                    .quality
                    .as_ref()
                    .is_some_and(|quality| quality.is_in_probation(now_ms))
        })
        .cloned()
        .collect();

    let candidates: Vec<AccountCandidate> = candidates
        .into_iter()
        .filter(|candidate| effective_priority_of(candidate) == best_priority)
        .collect();
    // 质量只在最终的最优有效优先级层内比较。低优先级备用池不能改变
    // 主层候选的中位数基准，否则会稀释或扭曲同层内质量排序。
    let baseline = AccountQualityBaseline::from_candidates(&candidates, config.quality_min_samples);

    let mut scored: Vec<(AccountCandidate, f64)> = candidates
        .into_iter()
        .map(|candidate| {
            let score = account_quality_score(&candidate, &baseline, config, now_ms);
            (candidate, score)
        })
        .collect();
    // 分数升序；同分时按 id 排序保证确定性。
    scored.sort_by(|(a, a_score), (b, b_score)| {
        a_score
            .partial_cmp(b_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.pool.id.cmp(&b.pool.id))
    });

    // 避让期探测流量：这是"不是真冷却，只是临时降低优先级"的落地。
    //
    // 仅靠罚分不够——被避让的池会排到 Top-K 之外拿到**零**流量，
    // 于是永远产生不了新样本来自证恢复，临时避让会变成永久放逐。
    // 因此按 `probe_share_percent` 的概率，直接从避让池中抽一个放行。
    let probe_share = f64::from(config.probe_share_percent.min(100)) / 100.0;
    if probe_share > 0.0 {
        // 层内的避让池 + 被连击挤出最优层的避让池，共同构成探测候选。
        let mut probationary: Vec<&AccountCandidate> = scored
            .iter()
            .map(|(candidate, _)| candidate)
            .filter(|candidate| {
                candidate
                    .quality
                    .as_ref()
                    .is_some_and(|quality| quality.is_in_probation(now_ms))
            })
            .collect();
        let in_tier_probationary = probationary.len();
        probationary.extend(probe_candidates.iter());

        // 全员避让时不走探测分支：此时避让罚分对所有池是常数，
        // 正常评分路径本身就是公平的，再抽一次反而丢掉了质量信号。
        // 注意只在"层内全是避让池且没有层外探测候选"时才算全员避让。
        let everyone_in_tier_is_probationary =
            in_tier_probationary == scored.len() && probe_candidates.is_empty();

        if !probationary.is_empty()
            && !everyone_in_tier_is_probationary
            && fastrand::f64() < probe_share
        {
            let picked = fastrand::usize(..probationary.len());
            return Some(probationary[picked].pool.clone());
        }
    }

    // Top-K 加权随机：只在最优的 K 个里按分差加权抽取。
    // 纯取最优会让所有实例同时扑向同一个池（羊群效应），
    // 而完全随机又会浪费质量信号——Top-K 是两者的平衡。
    let top_k = (config.quality_top_k.max(1) as usize).min(scored.len());
    let top = &scored[..top_k];
    let worst_score = top.last()?.1;
    let weight_of = |score: f64| (worst_score - score + 1.0).max(0.01);
    let total_weight: f64 = top.iter().map(|(_, score)| weight_of(*score)).sum();
    if !total_weight.is_finite() || total_weight <= 0.0 {
        return top.first().map(|(candidate, _)| candidate.pool.clone());
    }
    let mut roll = fastrand::f64() * total_weight;
    for (candidate, score) in top {
        roll -= weight_of(*score);
        if roll <= 0.0 {
            return Some(candidate.pool.clone());
        }
    }
    top.last().map(|(candidate, _)| candidate.pool.clone())
}

pub(super) fn account_resolved_model_allowed(pool: &Account, route: &DispatchRequest) -> bool {
    if pool.model_filter_mode != crate::common::contracts::models::ModelFilterMode::Denylist {
        return true;
    }
    let candidates = normalize_account_support_candidates_for_platform(
        pool.platform,
        route.resolution.upstream_model.as_deref(),
    );
    account_matches_supported_models_normalized(pool, Some(&candidates))
}

pub(super) fn account_matches_supported_models_normalized(
    pool: &Account,
    model_candidates: Option<&[String]>,
) -> bool {
    account_model_filter_allows_for_platform(
        pool.platform,
        pool.model_filter_mode,
        &pool.supported_models,
        model_candidates,
        pool.model_mapping_mode,
        &pool.model_mapping_rules,
    )
}

fn account_route_policy_allows(
    mode: RouteRuleMode,
    rules: &[String],
    endpoint: Option<&str>,
) -> bool {
    let Some(endpoint) = endpoint else {
        return true;
    };
    match mode {
        RouteRuleMode::AllowAll => true,
        RouteRuleMode::AllowList => rules.iter().any(|rule| route_rule_matches(rule, endpoint)),
        RouteRuleMode::DenyList => !rules.iter().any(|rule| route_rule_matches(rule, endpoint)),
    }
}

pub(super) fn account_route_allowed(pool: &Account, endpoint: Option<&str>) -> bool {
    account_route_policy_allows(pool.route_mode, &pool.route_rules, endpoint)
}

pub(super) fn account_eligibility_route_allowed(
    pool: &AccountEligibility,
    endpoint: Option<&str>,
) -> bool {
    account_route_policy_allows(pool.route_mode, &pool.route_rules, endpoint)
}

pub(super) fn account_eligibility_matches_supported_models(
    pool: &AccountEligibility,
    model_candidates: Option<&[String]>,
) -> bool {
    account_model_filter_allows_for_platform(
        pool.platform,
        pool.model_filter_mode,
        &pool.supported_models,
        model_candidates,
        pool.model_mapping_mode,
        &pool.model_mapping_rules,
    )
}

#[cfg(test)]
pub(super) fn account_matches_supported_models(
    pool: &Account,
    model_candidates: Option<&[Option<&str>]>,
) -> bool {
    if pool.supported_models.is_empty() {
        return true;
    }
    let Some(model_candidates) = model_candidates else {
        return account_matches_supported_models_normalized(pool, None);
    };
    let normalized = normalize_account_support_candidates_for_platform(
        pool.platform,
        model_candidates.iter().flatten().copied(),
    );
    account_matches_supported_models_normalized(pool, Some(&normalized))
}

pub(super) fn route_account_allowed(
    platform: Platform,
    config: &AccountsConfig,
    id: u64,
    endpoint: Option<&str>,
    models: Option<&[String]>,
) -> bool {
    let Some(endpoint) = endpoint else {
        return true;
    };
    let Some(route) = config.routes.match_endpoint(endpoint) else {
        return false;
    };
    route.enabled_for_platform(platform)
        && route.account_rule.allows_account(id)
        && models.is_none_or(|models| {
            models.iter().any(|model| {
                route_model_rule_allows_for_platform(
                    platform,
                    route.effective_model_rule(platform),
                    model,
                )
            })
        })
}

impl DispatchManager {
    pub(super) fn has_cached_eligible_pool_matching(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> bool {
        if !config.enabled {
            return false;
        }
        let Some(pools) = self.cached_static_pool_snapshot_for_platform(platform) else {
            return false;
        };
        let now = Utc::now();
        pools.iter().any(|pool| {
            pool.platform == platform
                && pool.enabled
                && !pool.is_auto_disabled_at(now)
                && route_account_allowed(platform, config, pool.id, endpoint, model_candidates)
                && account_eligibility_route_allowed(pool, endpoint)
                && account_eligibility_matches_supported_models(pool, model_candidates)
        })
    }

    pub(super) async fn has_eligible_pool_matching(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> bool {
        if !config.enabled {
            return false;
        }
        let pools = self.load_static_pool_snapshot_for_platform(platform).await;
        let now = Utc::now();
        pools.iter().any(|pool| {
            pool.platform == platform
                && pool.enabled
                && !pool.is_auto_disabled_at(now)
                && route_account_allowed(platform, config, pool.id, endpoint, model_candidates)
                && account_eligibility_route_allowed(pool, endpoint)
                && account_eligibility_matches_supported_models(pool, model_candidates)
        })
    }

    pub(super) fn has_cached_immediately_available_pool_matching(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> bool {
        if !config.enabled {
            return false;
        }
        let Some(authoritative_pools) =
            self.cached_authoritative_pool_snapshot_for_platform(platform)
        else {
            return false;
        };
        let pools = authoritative_pools
            .iter()
            .filter(|pool| {
                pool.platform == platform
                    && pool.enabled
                    && !pool.is_auto_disabled_now()
                    && route_account_allowed(platform, config, pool.id, endpoint, model_candidates)
                    && account_route_allowed(pool, endpoint)
                    && account_matches_supported_models_normalized(pool, model_candidates)
            })
            .cloned()
            .collect::<Vec<_>>();
        if pools.is_empty() {
            return false;
        }

        let requested_model_cooldowns: &[String] =
            if config.model_unavailable_cooldown_mode == ModelUnavailableCooldownMode::Model {
                model_candidates.unwrap_or(&[])
            } else {
                &[]
            };
        let pool_ids = pools.iter().map(|pool| pool.id).collect::<Vec<_>>();
        let key = SelectionRuntimeSnapshotKey {
            platform,
            pool_ids,
            models: requested_model_cooldowns.to_vec(),
        };
        let Some(cached_runtimes) = self.cached_selection_runtime_snapshots(&key) else {
            self.maybe_spawn_selection_runtime_snapshot_refresh(key);
            return false;
        };
        let selection = self.scan_pool_availability_from_filtered_pools_and_runtimes(
            platform,
            pools,
            materialize_selection_runtime_snapshots(cached_runtimes),
            config,
            true,
        );
        selection.selected_pool.is_some() || selection.availability.available_pools > 0
    }

    pub(super) async fn has_immediately_available_pool_matching(
        &self,
        platform: Platform,
        config: &AccountsConfig,
        model_candidates: Option<&[String]>,
        endpoint: Option<&str>,
        max_wait: Duration,
    ) -> bool {
        if !config.enabled {
            return false;
        }
        let max_wait = max_wait.max(Duration::from_millis(1));
        let check = async {
            let authoritative_pools = match self
                .load_authoritative_pool_snapshot_for_platform(platform)
                .await
            {
                Ok(pools) => pools,
                Err(err) => {
                    tracing::debug!(
                        unavailable_kind = err.kind.as_str(),
                        retry_after_ms = err.retry_after.as_millis() as u64,
                        "账号当前可用性检查未能快速加载权威快照"
                    );
                    return false;
                }
            };
            let cooldown_candidates = model_candidates.unwrap_or(&[]);
            let selection = self
                .scan_pool_availability_from_snapshot(
                    platform,
                    &authoritative_pools,
                    &HashSet::new(),
                    config,
                    true,
                    model_candidates,
                    Some(cooldown_candidates),
                    endpoint,
                )
                .await;
            selection.selected_pool.is_some() || selection.availability.available_pools > 0
        };
        match timeout(max_wait, check).await {
            Ok(available) => available,
            Err(_) => {
                tracing::debug!(
                    max_wait_ms = max_wait.as_millis() as u64,
                    "账号当前可用性检查超过本地调度保护预算，保持本地原始排队语义"
                );
                false
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn select_pool(
        &self,
        platform: Platform,
        excluded: &HashSet<u64>,
        config: &AccountsConfig,
    ) -> Option<Account> {
        self.scan_pool_availability_uncached(platform, excluded, config, true, None, None)
            .await
            .selected_pool
    }

    pub(super) async fn select_pool_for_route_from_snapshot(
        &self,
        authoritative_pools: &Arc<Vec<Account>>,
        excluded: &HashSet<u64>,
        config: &AccountsConfig,
        route: &DispatchRequest,
    ) -> PoolSelectionSnapshot {
        let support_candidates = normalize_account_support_candidates_for_platform(
            route.ctx.facts.platform,
            route.model_candidates_for_support().into_iter().flatten(),
        );
        let cooldown_candidates = route.model_cooldown_candidates();
        let filtered = authoritative_pools
            .iter()
            .any(|pool| !account_resolved_model_allowed(pool, route))
            .then(|| {
                Arc::new(
                    authoritative_pools
                        .iter()
                        .filter(|pool| account_resolved_model_allowed(pool, route))
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            });
        let authoritative_pools = filtered.as_ref().unwrap_or(authoritative_pools);
        self.scan_pool_availability_from_snapshot(
            route.ctx.facts.platform,
            authoritative_pools,
            excluded,
            config,
            true,
            Some(&support_candidates),
            Some(&cooldown_candidates),
            Some(&route.ctx.endpoint),
        )
        .await
    }

    pub(super) fn select_degraded_fallback_local_pool_from_snapshot(
        &self,
        authoritative_pools: &Arc<Vec<Account>>,
        excluded: &HashSet<u64>,
        route: &DispatchRequest,
        config: &AccountsConfig,
    ) -> Option<PoolSelectionSnapshot> {
        let support_candidates = normalize_account_support_candidates_for_platform(
            route.ctx.facts.platform,
            route.model_candidates_for_support().into_iter().flatten(),
        );
        let candidates = authoritative_pools
            .iter()
            .filter(|pool| {
                pool.platform == route.ctx.facts.platform
                    && !excluded.contains(&pool.id)
                    && pool.enabled
                    && !pool.is_auto_disabled_now()
                    && route_account_allowed(
                        route.ctx.facts.platform,
                        config,
                        pool.id,
                        Some(&route.ctx.endpoint),
                        Some(&support_candidates),
                    )
                    && account_route_allowed(pool, Some(&route.ctx.endpoint))
                    && account_resolved_model_allowed(pool, route)
                    && account_matches_supported_models_normalized(pool, Some(&support_candidates))
            })
            .cloned()
            .map(|pool| AccountCandidate {
                pool,
                in_flight: 0,
                transient_failure_streak: 0,
                quality: None,
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return None;
        }
        let eligible_pools = candidates.len();
        // 降级兜底路径**刻意只用优先级**：走到这里说明 Redis 不可用，
        // 而质量数据正是存在 Redis 里的——此时它要么读不到、要么已经陈旧，
        // 拿它做调度决策比不用更危险。
        let selected_pool = select_account_candidate_legacy(candidates, config)?;
        Some(PoolSelectionSnapshot {
            selected_pool: Some(selected_pool),
            availability: PoolAvailabilitySnapshot {
                eligible_pools,
                available_pools: 1,
                ..PoolAvailabilitySnapshot::default()
            },
            degraded_fallback_local_lease: true,
        })
    }

    #[cfg(test)]
    pub(super) async fn select_pool_for_route(
        &self,
        excluded: &HashSet<u64>,
        config: &AccountsConfig,
        route: &DispatchRequest,
    ) -> PoolSelectionSnapshot {
        if !config.enabled {
            return PoolSelectionSnapshot::default();
        }
        let authoritative_pools = match self
            .load_authoritative_pool_snapshot_for_platform(route.ctx.facts.platform)
            .await
        {
            Ok(pools) => pools,
            Err(unavailable) => return selection_unavailable_snapshot(unavailable),
        };
        self.select_pool_for_route_from_snapshot(&authoritative_pools, excluded, config, route)
            .await
    }

    #[cfg(test)]
    pub(super) async fn scan_pool_availability_uncached(
        &self,
        platform: Platform,
        excluded: &HashSet<u64>,
        config: &AccountsConfig,
        include_selection: bool,
        model_candidates: Option<&[Option<&str>]>,
        model_cooldown_candidates: Option<&[String]>,
    ) -> PoolSelectionSnapshot {
        if !config.enabled {
            return PoolSelectionSnapshot::default();
        }
        let authoritative_pools = match self
            .load_authoritative_pool_snapshot_for_platform(platform)
            .await
        {
            Ok(pools) => pools,
            Err(unavailable) => return selection_unavailable_snapshot(unavailable),
        };
        let normalized_candidates = model_candidates.map(|candidates| {
            normalize_account_support_candidates_for_platform(
                platform,
                candidates.iter().flatten().copied(),
            )
        });
        self.scan_pool_availability_from_snapshot(
            platform,
            &authoritative_pools,
            excluded,
            config,
            include_selection,
            normalized_candidates.as_deref(),
            model_cooldown_candidates,
            None,
        )
        .await
    }

    pub(super) async fn scan_pool_availability_from_snapshot(
        &self,
        platform: Platform,
        authoritative_pools: &Arc<Vec<Account>>,
        excluded: &HashSet<u64>,
        config: &AccountsConfig,
        include_selection: bool,
        model_candidates: Option<&[String]>,
        model_cooldown_candidates: Option<&[String]>,
        endpoint: Option<&str>,
    ) -> PoolSelectionSnapshot {
        if !config.enabled {
            return PoolSelectionSnapshot::default();
        }
        let pools = authoritative_pools
            .iter()
            .filter(|pool| {
                pool.platform == platform
                    && !excluded.contains(&pool.id)
                    && pool.enabled
                    && !pool.is_auto_disabled_now()
                    && route_account_allowed(platform, config, pool.id, endpoint, model_candidates)
                    && account_route_allowed(pool, endpoint)
                    && account_matches_supported_models_normalized(pool, model_candidates)
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut availability = PoolAvailabilitySnapshot {
            eligible_pools: pools.len(),
            ..PoolAvailabilitySnapshot::default()
        };
        if pools.is_empty() {
            return PoolSelectionSnapshot {
                selected_pool: None,
                availability,
                degraded_fallback_local_lease: false,
            };
        }
        let requested_model_cooldowns: &[String] =
            if config.model_unavailable_cooldown_mode == ModelUnavailableCooldownMode::Model {
                model_cooldown_candidates.unwrap_or(&[])
            } else {
                &[]
            };
        let pool_ids = pools.iter().map(|pool| pool.id).collect::<Vec<_>>();
        let runtimes = match self
            .load_selection_runtime_snapshots(platform, &pool_ids, requested_model_cooldowns)
            .await
        {
            Ok(runtimes) => runtimes,
            Err(err) => {
                if let Some(open) = err
                    .downcast_ref::<AccountCoordinatorOpen>()
                    .filter(|open| open.kind == AccountCoordinatorOpenKind::AdmissionSaturated)
                {
                    availability.temporary_unavailable_pools = pools.len();
                    availability.wait_reason = Some(PoolCapacityWaitReason::Full);
                    availability.wait_for = Some(open.retry_after);
                    return PoolSelectionSnapshot {
                        selected_pool: None,
                        availability,
                        degraded_fallback_local_lease: false,
                    };
                }
                let recovery_wait = err.downcast_ref::<AccountCoordinatorGuardError>().and_then(
                    |guard| match &guard.state {
                        AccountCoordinatorGuardState::Recovering { remaining, .. } => {
                            Some(*remaining)
                        }
                        _ => None,
                    },
                );
                tracing::debug!(
                    pool_count = pools.len(),
                    error = %err,
                    "批量读取账号 Redis 调度协调状态失败，暂停账号准入"
                );
                availability.temporary_unavailable_pools = pools.len();
                availability.coordinator_unavailable = true;
                availability.coordinator_unavailable_kind =
                    Some(PoolCoordinatorUnavailableKind::RedisError);
                availability.wait_reason = Some(PoolCapacityWaitReason::CoordinatorUnavailable);
                availability.wait_for = recovery_wait;
                return PoolSelectionSnapshot {
                    selected_pool: None,
                    availability,
                    degraded_fallback_local_lease: false,
                };
            }
        };
        self.scan_pool_availability_from_filtered_pools_and_runtimes(
            platform,
            pools,
            runtimes,
            config,
            include_selection,
        )
    }

    pub(super) fn scan_pool_availability_from_filtered_pools_and_runtimes(
        &self,
        platform: Platform,
        pools: Vec<Account>,
        runtimes: Vec<anyhow::Result<PoolRuntimeSnapshot>>,
        config: &AccountsConfig,
        include_selection: bool,
    ) -> PoolSelectionSnapshot {
        let mut candidates = include_selection.then(Vec::new);
        let mut availability = PoolAvailabilitySnapshot {
            eligible_pools: pools.len(),
            ..PoolAvailabilitySnapshot::default()
        };
        for (pool, runtime) in pools.into_iter().zip(runtimes) {
            if pool.platform != platform {
                availability.eligible_pools = availability.eligible_pools.saturating_sub(1);
                continue;
            }
            let runtime = match runtime {
                Ok(runtime) => runtime,
                Err(err) => {
                    tracing::debug!(
                        pool_id = pool.id,
                        error = %err,
                        "账号 Redis cooldown 状态无效，仅隔离当前池"
                    );
                    availability.invalid_runtime_pools += 1;
                    availability.temporary_unavailable_pools += 1;
                    continue;
                }
            };
            let in_flight = runtime.in_flight;
            let global_in_flight = runtime.global_in_flight;
            let mut cooldown_remaining_secs = runtime.pool_cooldown_remaining_secs;
            let mut cooldown_reason = runtime.pool_cooldown_reason;
            let mut cooldown_scope =
                (cooldown_remaining_secs > 0).then_some(PoolCooldownScope::Pool);
            if let Some((model_remaining_secs, model_reason)) = (cooldown_remaining_secs == 0)
                .then_some(runtime.model_cooldown)
                .flatten()
            {
                cooldown_remaining_secs = model_remaining_secs;
                cooldown_reason = model_reason;
                cooldown_scope = Some(PoolCooldownScope::Model);
            }
            // Soft failures are a short-lived health signal, not a hard filter.
            // They must affect ranking even when no pool cooldown exists so a
            // healthy lower-priority pool can take over during upstream jitter.
            let transient_failure_streak = runtime.transient_failure_streak;
            match Self::skip_reason(
                &pool,
                in_flight,
                global_in_flight,
                cooldown_remaining_secs,
                config,
            )
            .as_deref()
            {
                None => {
                    availability.available_pools += 1;
                    if let Some(candidates) = candidates.as_mut() {
                        candidates.push(AccountCandidate {
                            pool,
                            in_flight,
                            transient_failure_streak,
                            quality: runtime.quality,
                        });
                    }
                }
                Some("pool_concurrency_full" | "global_concurrency_full") => {
                    availability.temporary_unavailable_pools += 1;
                    if availability.wait_reason.is_none() {
                        availability.wait_reason = Some(PoolCapacityWaitReason::Full);
                    }
                }
                Some("cooldown") => {
                    availability.temporary_unavailable_pools += 1;
                    availability.mark_cooldown(
                        cooldown_remaining_secs,
                        cooldown_reason,
                        cooldown_scope.unwrap_or(PoolCooldownScope::Pool),
                    );
                }
                _ => {}
            }
        }
        if availability.available_pools == 0 && availability.invalid_runtime_pools > 0 {
            availability.coordinator_unavailable = true;
            availability.coordinator_unavailable_kind =
                Some(PoolCoordinatorUnavailableKind::RedisError);
            availability.wait_reason = Some(PoolCapacityWaitReason::CoordinatorUnavailable);
        }
        if let Some(candidates) = candidates.as_ref() {
            self.schedule_relative_quality_probation(candidates, config);
        }
        let selected_pool = if availability.coordinator_unavailable {
            None
        } else {
            candidates.and_then(|candidates| {
                select_account_candidate(candidates, config, account_now_ms())
            })
        };
        PoolSelectionSnapshot {
            selected_pool,
            availability,
            degraded_fallback_local_lease: false,
        }
    }

    #[cfg(test)]
    pub(super) async fn pool_availability_snapshot(
        &self,
        platform: Platform,
        excluded: &HashSet<u64>,
        config: &AccountsConfig,
    ) -> PoolAvailabilitySnapshot {
        self.pool_availability_snapshot_inner(platform, excluded, config, true)
            .await
    }

    #[cfg(test)]
    pub(super) async fn pool_availability_snapshot_inner(
        &self,
        platform: Platform,
        excluded: &HashSet<u64>,
        config: &AccountsConfig,
        allow_cache: bool,
    ) -> PoolAvailabilitySnapshot {
        if !config.enabled {
            return PoolAvailabilitySnapshot::default();
        }
        let cacheable = allow_cache && excluded.is_empty();
        let cache_key = platform.as_str();
        let now = Instant::now();
        let cached_snapshot = cacheable
            .then(|| {
                self.availability_cache
                    .lock()
                    .as_ref()
                    .filter(|cached| cached.cache_key == cache_key && cached.expires_at > now)
                    .map(|cached| cached.snapshot.clone())
            })
            .flatten();
        if let Some(snapshot) = cached_snapshot {
            return snapshot;
        }

        let snapshot = self
            .scan_pool_availability_uncached(platform, excluded, config, false, None, None)
            .await
            .availability;
        if cacheable {
            *self.availability_cache.lock() = Some(CachedPoolAvailabilitySnapshot {
                cache_key: cache_key.to_string(),
                snapshot: snapshot.clone(),
                expires_at: Instant::now() + ACCOUNT_AVAILABILITY_CACHE_TTL,
            });
        }
        snapshot
    }

    pub(super) fn skip_reason(
        pool: &Account,
        in_flight: u32,
        global_in_flight: u32,
        cooldown_remaining_secs: u64,
        config: &AccountsConfig,
    ) -> Option<String> {
        if !config.enabled {
            return Some("accounts_disabled".to_string());
        }
        if !pool.enabled {
            return Some("disabled".to_string());
        }
        if pool.is_auto_disabled_now() {
            return Some("auto_disabled".to_string());
        }
        if cooldown_remaining_secs > 0 {
            return Some("cooldown".to_string());
        }
        let per_pool_max = pool.max_concurrent_requests.max(1);
        if in_flight >= per_pool_max {
            return Some("pool_concurrency_full".to_string());
        }
        let global_max = config.effective_global_max_concurrent_requests(pool.platform);
        if global_max > 0 && global_in_flight >= global_max {
            return Some("global_concurrency_full".to_string());
        }
        None
    }
}

#[cfg(test)]
#[path = "selection_g2_tests.rs"]
mod g2_tests;
