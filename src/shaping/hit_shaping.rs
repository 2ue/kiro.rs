use super::CacheUsage;
use super::reported::{cap_cache_creation_breakdown, splitmix64};
use super::simulation::usage_has_cache;
use crate::billing::pricing::ModelPricing;
use crate::config::CacheHitShapingPolicy;

/// 命中率整形的请求级输入。
#[derive(Debug, Clone, Copy)]
pub struct CacheHitShapingInput {
    pub policy: CacheHitShapingPolicy,
    /// 请求带历史或本地前缀命中，说明存在可复用前缀。
    pub has_reusable_prefix: bool,
    /// creation control 是否放行本次写入；不放行时优先用 input 承担非读取部分。
    pub creation_allowed: bool,
    /// 原始（未整形）usage，作为计费下限的基准。
    pub raw: CacheUsage,
    /// 模型单价；None 时跳过计费下限。
    pub pricing: Option<ModelPricing>,
    /// 下游 input 的允许范围（来自 reportedUsage.input）；max 为 0 表示不限。
    pub input_min_tokens: i32,
    pub input_max_tokens: i32,
    /// 下游 cache_read / cache_creation 最终上限（0 表示不限）。
    pub max_cache_read_tokens: i32,
    pub max_cache_creation_tokens: i32,
    pub seed: u64,
}

/// 在最终下游 usage 上执行命中率、计费下限和小值整形。
///
/// 总量 `input + read + creation` 保持不变，在总量内重新分配：
/// 1. 按目标命中率（含浮动）确定读取占比，其余为非读取部分；
///    放行写入时非读取部分优先记为写入（input 保持原值），不放行时记为读取 / input；
/// 2. 计费低于原始计费 × `min_cost_ratio` 时降低读取占比，直到不亏损；
/// 3. 非零但过小的读写抬到最小值。
///
/// 是否写入只由 creation control 决定：未放行的请求最终写入为 0，计费差额全部由 input
/// 补足（此时 input 可以超过 reportedUsage.input 上限）。`costFloorTopUpInput` 关闭时
/// 不往 input 补差额：写入补到上限后仍不足的部分直接舍弃，计费可以低于下限。
/// 优先级：写入频次控制 > 不亏损 > 读写上限 > 命中率。
pub fn shape_cache_hit_usage(usage: CacheUsage, input: CacheHitShapingInput) -> CacheUsage {
    let policy = input.policy.normalized();
    if !policy.enabled {
        return usage;
    }
    let usage = normalize_shaped_cache_usage(usage);
    let total = usage.reported_total_input_tokens();
    if total <= 1 {
        return usage;
    }

    let bounds = ShapingBounds::new(&usage, &input);
    let floor = input
        .pricing
        .filter(|_| policy.min_cost_ratio > 0.0)
        .map(|pricing| pricing.estimate(input.raw) * policy.min_cost_ratio);
    let mut shaped = usage;

    let reusable = input.has_reusable_prefix || usage.cache_read_input_tokens > 0;
    let jitter_unit = (splitmix64(input.seed ^ 0x3c6e_f372_fe94_f82b) % 10_001) as f64 / 10_000.0;
    let target = (policy.target_hit_ratio + policy.ratio_jitter * jitter_unit)
        .min(CacheHitShapingPolicy::MAX_TARGET_HIT_RATIO);
    let shape_ratio = reusable && policy.target_hit_ratio > 0.0;
    if shape_ratio {
        shaped = solve_split(
            &usage,
            total,
            target,
            &bounds,
            policy,
            input.creation_allowed,
        );
        if let (Some(floor), Some(pricing)) = (floor, input.pricing)
            && !meets_floor(pricing, &shaped, floor)
        {
            shaped = if policy.read_aware_cost_floor {
                raise_cost_at_ratio(
                    shaped,
                    pricing,
                    floor,
                    target,
                    &bounds,
                    input.creation_allowed,
                    policy.cost_floor_top_up_input,
                )
            } else {
                lossless_split(
                    &usage, total, target, &bounds, policy, &input, pricing, floor,
                )
                .unwrap_or(shaped)
            };
        }
    }

    raise_small_cache_fields(&mut shaped, policy, &bounds, input.creation_allowed);
    if !input.creation_allowed && shaped.cache_creation_input_tokens > 0 {
        // creation control 未放行：本次不上报写入，并回 input。
        shaped.input_tokens = shaped
            .input_tokens
            .saturating_add(shaped.cache_creation_input_tokens);
        shaped.cache_creation_input_tokens = 0;
    }
    if let (Some(floor), Some(pricing)) = (floor, input.pricing) {
        raise_cost_to_floor(
            &mut shaped,
            pricing,
            floor,
            policy,
            &bounds,
            input.creation_allowed,
        );
    }
    // 放行写入时把写入抬到最小比例，然后再补读取保持命中率。
    raise_creation_to_min(&mut shaped, &input, policy, &bounds);
    if shape_ratio {
        // 总量内受计费下限限制达不到目标时，在总量之外追加读取：只增不减，计费不会下降。
        raise_read_to_ratio(&mut shaped, target, bounds.read_cap);
    }
    normalize_shaped_cache_usage(shaped)
}

/// 冷请求（本次没有任何真实或本地缓存命中）的最终下游 usage 约束。
///
/// 没有可读取的前缀时：读取必须为 0，`input + 写入` 不超过真实输入总量 `raw`，
/// 放大、命中率整形和 input 差额都不能在真实输入之外凭空产生读取 / 写入。
/// - `raw` 带缓存字段（上游 metadata 的真实缓存）时不做约束；
/// - 有写入时：input 保留已按 reportedUsage.input 采样的值，真实总量的其余部分记为写入；
/// - 没有写入（creation control 未放行）但原先带缓存字段时：全部记为 input；
/// - 原先没有任何缓存字段时：只把 input 截到真实总量，不改变 input 采样结果；
/// - input 超过 `input_max_tokens`（0 表示不限）且有写入时，超出部分记为写入；
/// - 非零但低于 `min_cache_creation_tokens` 的写入并回 input。
pub fn constrain_cold_cache_usage(
    usage: CacheUsage,
    raw: CacheUsage,
    input_max_tokens: i32,
    min_cache_creation_tokens: i32,
) -> CacheUsage {
    if usage_has_cache(&raw) {
        return usage;
    }
    let raw_total = raw.reported_total_input_tokens();
    let mut usage = usage;
    let had_cache = usage_has_cache(&usage);
    usage.cache_read_input_tokens = 0;

    let writes = usage.cache_creation_input_tokens > 0;
    let mut input = usage.input_tokens.max(0).min(raw_total);
    if raw_total > 0 && input == 0 {
        input = 1;
    }
    let mut creation = if writes {
        if input < raw_total {
            raw_total - input
        } else {
            // input 已占满真实总量（如 reportedUsage.input 为 raw）：写入从 input 中拆出，
            // 不超过本次写入，input 至少保留 1。
            let creation = usage
                .cache_creation_input_tokens
                .min(raw_total.saturating_sub(1))
                .max(0);
            input = raw_total - creation;
            creation
        }
    } else {
        if had_cache {
            input = raw_total;
        }
        0
    };
    if writes && input_max_tokens > 0 && input > input_max_tokens {
        creation += input - input_max_tokens;
        input = input_max_tokens;
    }
    if creation > 0 && creation < min_cache_creation_tokens.max(0) {
        input += creation;
        creation = 0;
    }

    usage.input_tokens = input;
    usage.cache_creation_input_tokens = creation;
    normalize_shaped_cache_usage(usage)
}

#[derive(Debug, Clone, Copy)]
struct ShapingBounds {
    input_min: i32,
    input_max: i32,
    read_cap: i32,
    creation_cap: i32,
}

impl ShapingBounds {
    fn new(usage: &CacheUsage, input: &CacheHitShapingInput) -> Self {
        let cap = |value: i32| if value > 0 { value } else { i32::MAX };
        let input_max = cap(input.input_max_tokens);
        let input_min = input.input_min_tokens.max(0).min(input_max);
        // input 已经超过上限时（上游 usage 本身更大），不强行压低。
        let input_max = input_max.max(usage.input_tokens.min(input_min.max(input_max)));
        let policy = input.policy.normalized();
        let mut read_cap = cap(input.max_cache_read_tokens);
        if policy.max_read_multiplier > 0.0 {
            let raw_input = input.raw.reported_total_input_tokens().max(1) as f64;
            let multiplier_cap = (raw_input * policy.max_read_multiplier)
                .round()
                .clamp(1.0, i32::MAX as f64) as i32;
            read_cap = read_cap.min(multiplier_cap);
        }
        Self {
            input_min,
            input_max,
            read_cap,
            creation_cap: cap(input.max_cache_creation_tokens),
        }
    }
}

/// 放行写入时，把写入抬到原始输入 × `min_creation_ratio`。
fn raise_creation_to_min(
    usage: &mut CacheUsage,
    input: &CacheHitShapingInput,
    policy: CacheHitShapingPolicy,
    bounds: &ShapingBounds,
) {
    if !input.creation_allowed || policy.min_creation_ratio <= 0.0 {
        return;
    }
    let raw_input = input.raw.reported_total_input_tokens().max(0) as f64;
    let min_creation = (raw_input * policy.min_creation_ratio)
        .round()
        .clamp(0.0, i32::MAX as f64) as i32;
    let min_creation = min_creation
        .max(policy.min_cache_creation_tokens.max(0))
        .min(bounds.creation_cap);
    if usage.cache_creation_input_tokens < min_creation {
        usage.cache_creation_input_tokens = min_creation;
    }
}

/// 在总量 `total` 内按读取占比 `ratio` 分配。
fn solve_split(
    usage: &CacheUsage,
    total: i32,
    ratio: f64,
    bounds: &ShapingBounds,
    policy: CacheHitShapingPolicy,
    allow_creation: bool,
) -> CacheUsage {
    let ratio = ratio.clamp(0.0, CacheHitShapingPolicy::MAX_TARGET_HIT_RATIO);
    let mut read = ((total as f64) * ratio).round() as i32;
    read = read.clamp(0, total).min(bounds.read_cap);
    let non_read = total - read;

    let min_creation = policy.min_cache_creation_tokens.max(0);
    let (mut input, mut creation) = if allow_creation {
        let input = usage
            .input_tokens
            .clamp(bounds.input_min, bounds.input_max)
            .min(non_read);
        (input, non_read - input)
    } else {
        // 未放行写入：非读取部分记为 input，超出 input 上限的部分并入读取，
        // 读取到上限后仍有剩余时留在 input（允许超过 input 上限），不记写入。
        let input = non_read
            .clamp(bounds.input_min, bounds.input_max)
            .min(non_read);
        let overflow = non_read - input;
        let to_read = overflow.min(bounds.read_cap.saturating_sub(read).max(0));
        (input.saturating_add(overflow - to_read), 0)
    };
    if creation > 0 && creation < min_creation {
        if allow_creation && non_read.saturating_sub(min_creation) >= bounds.input_min {
            creation = min_creation;
            input = non_read - creation;
        } else if non_read <= bounds.input_max {
            input = non_read;
            creation = 0;
        }
    }
    if creation > bounds.creation_cap {
        let excess = creation - bounds.creation_cap;
        creation = bounds.creation_cap;
        input = input.saturating_add(excess);
    }
    let read = total - input - creation;
    CacheUsage {
        input_tokens: input,
        cache_read_input_tokens: read.max(0),
        cache_creation_input_tokens: creation,
        ..*usage
    }
}

/// 计费不足时降低读取占比，找到不亏损的最大占比。
#[allow(clippy::too_many_arguments)]
fn lossless_split(
    usage: &CacheUsage,
    total: i32,
    target: f64,
    bounds: &ShapingBounds,
    policy: CacheHitShapingPolicy,
    input: &CacheHitShapingInput,
    pricing: ModelPricing,
    floor: f64,
) -> Option<CacheUsage> {
    let allow_creation = input.creation_allowed;
    {
        let split = |ratio: f64| solve_split(usage, total, ratio, bounds, policy, allow_creation);
        if !meets_floor(pricing, &split(0.0), floor) {
            return None;
        }
        let (mut low, mut high) = (0.0_f64, target);
        for _ in 0..40 {
            let mid = (low + high) / 2.0;
            if meets_floor(pricing, &split(mid), floor) {
                low = mid;
            } else {
                high = mid;
            }
        }
        // 触及不亏损上限时向下浮动，避免每次都是同一个占比。
        let jitter_unit =
            (splitmix64(input.seed ^ 0x9f1d_2b7c_44e8_a613) % 10_001) as f64 / 10_000.0;
        let ratio = (low - policy.ratio_jitter * jitter_unit).max(0.0);
        let shaped = split(ratio);
        if meets_floor(pricing, &shaped, floor) {
            return Some(shaped);
        }
        Some(split(low))
    }
}

/// 计费下限计入读取（`readAwareCostFloor`）：计费不足时保持目标命中率，按比例同时增加
/// 非读取部分和读取，直到计费达到下限。
///
/// 每增加 1 个非读取 token 同时增加 `ratio / (1 - ratio)` 个读取，读取的费用也算进下限，
/// 所以达到同样的计费需要的总量比"非读取单独满足下限、再在外面追加读取"小得多。
/// 非读取部分放行写入时先记为写入（到写入上限为止），之后记为 input（与 [`raise_cost_to_floor`]
/// 一致，不受 input 上限约束）；读取到上限后只增加非读取部分，命中率可以低于目标。
/// `top_up_input` 为 false 时写入到上限（或未放行写入）即停止，不再增加 input。
#[allow(clippy::too_many_arguments)]
fn raise_cost_at_ratio(
    mut usage: CacheUsage,
    pricing: ModelPricing,
    floor: f64,
    ratio: f64,
    bounds: &ShapingBounds,
    creation_allowed: bool,
    top_up_input: bool,
) -> CacheUsage {
    let ratio = ratio.clamp(0.0, CacheHitShapingPolicy::MAX_TARGET_HIT_RATIO);
    let reads_per_non_read = ratio / (1.0 - ratio);
    // 每轮要么补足计费，要么用完写入上限，要么用完读取上限（含把读取补到上限的一轮），
    // 最多四轮；多留几轮余量。
    for _ in 0..8 {
        let gap = floor - pricing.estimate(usage);
        if gap <= 0.0 {
            break;
        }
        let creation_room = if creation_allowed && pricing.cache_creation_input_token_cost > 0.0 {
            (i64::from(bounds.creation_cap) - i64::from(usage.cache_creation_input_tokens.max(0)))
                .max(0)
        } else {
            0
        };
        let (unit_cost, room) = if creation_room > 0 {
            (pricing.cache_creation_input_token_cost, creation_room)
        } else if top_up_input {
            (pricing.input_cost_per_token, i64::from(i32::MAX))
        } else {
            break;
        };
        let read_room =
            (i64::from(bounds.read_cap) - i64::from(usage.cache_read_input_tokens.max(0))).max(0);
        let read_share = if read_room > 0 {
            reads_per_non_read
        } else {
            0.0
        };
        let cost_per_non_read = unit_cost + read_share * pricing.cache_read_input_token_cost;
        if cost_per_non_read <= 0.0 {
            break;
        }
        let mut non_read = (gap / cost_per_non_read).ceil().clamp(0.0, i32::MAX as f64) as i64;
        non_read = non_read.min(room);
        if read_share > 0.0 {
            non_read = non_read.min((read_room as f64 / read_share).floor() as i64);
        }
        if non_read <= 0 {
            // 剩余的读取空间不够再加 1 个非读取 token：不再增加读取，下一轮只补非读取部分。
            if read_share > 0.0 {
                usage.cache_read_input_tokens = usage.cache_read_input_tokens.max(0)
                    + read_room.min(i64::from(i32::MAX)) as i32;
                continue;
            }
            break;
        }
        let read = ((non_read as f64) * read_share).round() as i64;
        let read = read.min(read_room);
        if creation_room > 0 {
            usage.cache_creation_input_tokens =
                (i64::from(usage.cache_creation_input_tokens.max(0)) + non_read)
                    .min(i64::from(i32::MAX)) as i32;
        } else {
            usage.input_tokens = usage.input_tokens.saturating_add(non_read as i32);
        }
        usage.cache_read_input_tokens = (i64::from(usage.cache_read_input_tokens.max(0)) + read)
            .min(i64::from(i32::MAX)) as i32;
    }
    usage
}

/// 增加 read 使 read / (input + read + creation) >= ratio。
fn raise_read_to_ratio(usage: &mut CacheUsage, ratio: f64, read_cap: i32) {
    let others = usage
        .input_tokens
        .max(0)
        .saturating_add(usage.cache_creation_input_tokens.max(0)) as f64;
    if others <= 0.0 || ratio <= 0.0 {
        return;
    }
    let needed = ((ratio * others) / (1.0 - ratio))
        .ceil()
        .min(read_cap as f64) as i32;
    if usage.cache_read_input_tokens < needed {
        usage.cache_read_input_tokens = needed;
    }
}

fn meets_floor(pricing: ModelPricing, usage: &CacheUsage, floor: f64) -> bool {
    pricing.estimate(*usage) >= floor * (1.0 - 1e-9)
}

/// 总量内已无法不亏损时（例如总量本身过小，或写入被最终上限截断）补足计费：
/// 放行写入时先增加写入、写入到上限后增加 input；未放行时只增加 input。
/// 补到 input 的部分不受 input 上限约束，保证计费下限优先于读写上限；
/// `costFloorTopUpInput` 关闭时不补 input，剩余差额舍弃。
fn raise_cost_to_floor(
    usage: &mut CacheUsage,
    pricing: ModelPricing,
    floor: f64,
    policy: CacheHitShapingPolicy,
    bounds: &ShapingBounds,
    creation_allowed: bool,
) {
    if meets_floor(pricing, usage, floor) {
        return;
    }
    if creation_allowed && pricing.cache_creation_input_token_cost > 0.0 {
        let gap = floor - pricing.estimate(*usage);
        let existing = usage.cache_creation_input_tokens.max(0) as i64;
        let mut tokens = (gap / pricing.cache_creation_input_token_cost).ceil() as i64;
        let min_creation = policy.min_cache_creation_tokens.max(0) as i64;
        if existing + tokens < min_creation {
            tokens = min_creation - existing;
        }
        let room = (bounds.creation_cap as i64 - existing).max(0);
        let add = tokens.min(room).max(0);
        if existing + add >= min_creation || existing > 0 {
            usage.cache_creation_input_tokens = (existing + add).min(i32::MAX as i64) as i32;
        }
    }
    // 写入到达上限（或本次未放行写入）后仍不足时，差额全部记入 input，不受 input 上限约束：
    // 计费下限优先于读写上限，否则超长上下文会被写入上限截断后低于下限。
    if policy.cost_floor_top_up_input
        && !meets_floor(pricing, usage, floor)
        && pricing.input_cost_per_token > 0.0
    {
        let gap = floor - pricing.estimate(*usage);
        let tokens = (gap / pricing.input_cost_per_token).ceil();
        let tokens = tokens.clamp(0.0, i32::MAX as f64) as i32;
        usage.input_tokens = usage.input_tokens.saturating_add(tokens);
    }
}

/// 非零但低于最小值的读写抬到最小值；未放行写入或写入超过上限时，小写入并回 input。
fn raise_small_cache_fields(
    usage: &mut CacheUsage,
    policy: CacheHitShapingPolicy,
    bounds: &ShapingBounds,
    creation_allowed: bool,
) {
    let min_read = policy.min_cache_read_tokens.max(0);
    let read = usage.cache_read_input_tokens.max(0);
    if read > 0 && read < min_read {
        usage.cache_read_input_tokens = min_read.min(bounds.read_cap);
    }

    let min_creation = policy.min_cache_creation_tokens.max(0);
    let creation = usage.cache_creation_input_tokens.max(0);
    if creation > 0 && creation < min_creation {
        if creation_allowed && min_creation <= bounds.creation_cap {
            usage.cache_creation_input_tokens = min_creation;
        } else {
            usage.input_tokens = usage.input_tokens.saturating_add(creation);
            usage.cache_creation_input_tokens = 0;
        }
    }
}

pub(super) fn normalize_cache_usage_breakdown(mut usage: CacheUsage) -> CacheUsage {
    usage.input_tokens = usage.input_tokens.max(0);
    usage.cache_read_input_tokens = usage.cache_read_input_tokens.max(0);
    usage.cache_creation_input_tokens = usage.cache_creation_input_tokens.max(0);
    let (cache5m, cache1h) = cap_cache_creation_breakdown(
        usage.cache_creation_5m_input_tokens,
        usage.cache_creation_1h_input_tokens,
        usage.cache_creation_input_tokens,
    );
    usage.cache_creation_5m_input_tokens = cache5m;
    usage.cache_creation_1h_input_tokens = cache1h;
    usage.total_input_tokens = usage.reported_total_input_tokens();
    usage
}

/// 命中率整形专用：在 [`normalize_cache_usage_breakdown`] 基础上，把被抬高的写入按已有
/// TTL 归属补齐（只有 1h 时归入 1h，否则归入 5m），保证 5m + 1h == creation。
pub(crate) fn normalize_shaped_cache_usage(usage: CacheUsage) -> CacheUsage {
    let mut usage = normalize_cache_usage_breakdown(usage);
    let assigned = usage
        .cache_creation_5m_input_tokens
        .saturating_add(usage.cache_creation_1h_input_tokens);
    let remainder = usage
        .cache_creation_input_tokens
        .saturating_sub(assigned)
        .max(0);
    if usage.cache_creation_1h_input_tokens > 0 && usage.cache_creation_5m_input_tokens == 0 {
        usage.cache_creation_1h_input_tokens = usage
            .cache_creation_1h_input_tokens
            .saturating_add(remainder);
    } else {
        usage.cache_creation_5m_input_tokens = usage
            .cache_creation_5m_input_tokens
            .saturating_add(remainder);
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::super::RawUsage;
    use super::super::simulation::{CacheAmplification, CacheSimulation};
    use super::super::tracker::PromptCacheUsage;
    use super::*;

    fn hit_ratio(usage: CacheUsage) -> f64 {
        let total =
            usage.input_tokens + usage.cache_read_input_tokens + usage.cache_creation_input_tokens;
        usage.cache_read_input_tokens as f64 / total as f64
    }

    fn sonnet_pricing() -> ModelPricing {
        ModelPricing {
            tier_threshold_tokens: None,
            input_cost_per_token_above_threshold: None,
            output_cost_per_token_above_threshold: None,
            cache_read_input_token_cost_above_threshold: None,
            input_cost_per_token: 0.000003,
            output_cost_per_token: 0.000015,
            cache_creation_input_token_cost: 0.00000375,
            cache_creation_1h_input_token_cost: 0.0,
            cache_read_input_token_cost: 0.0000003,
        }
    }

    fn shaping(target: f64, min_tokens: i32, min_cost_ratio: f64) -> CacheHitShapingPolicy {
        CacheHitShapingPolicy {
            enabled: true,
            target_hit_ratio: target,
            ratio_jitter: 0.04,
            min_cache_read_tokens: min_tokens,
            min_cache_creation_tokens: min_tokens,
            min_cost_ratio,
            max_read_multiplier: 0.0,
            min_creation_ratio: 0.0,
            read_aware_cost_floor: false,
            cost_floor_top_up_input: true,
        }
    }

    fn raw_input(tokens: i32, output: i32) -> CacheUsage {
        RawUsage::uncached(tokens, output).to_cache_usage()
    }

    fn input(policy: CacheHitShapingPolicy, raw: CacheUsage) -> CacheHitShapingInput {
        CacheHitShapingInput {
            policy,
            has_reusable_prefix: true,
            creation_allowed: true,
            raw,
            pricing: Some(sonnet_pricing()),
            input_min_tokens: 1,
            input_max_tokens: 20_000,
            max_cache_read_tokens: 0,
            max_cache_creation_tokens: 0,
            seed: 0,
        }
    }

    fn usage(input: i32, read: i32, creation: i32, output: i32) -> CacheUsage {
        CacheUsage {
            total_input_tokens: input + read + creation,
            input_tokens: input,
            output_tokens: output,
            cache_creation_input_tokens: creation,
            cache_read_input_tokens: read,
            cache_creation_5m_input_tokens: creation,
            cache_creation_1h_input_tokens: 0,
        }
    }

    fn sum(usage: CacheUsage) -> i32 {
        usage.input_tokens + usage.cache_read_input_tokens + usage.cache_creation_input_tokens
    }

    #[test]
    fn hit_shaping_reaches_target_keeps_total_and_writes() {
        // minea 放大后的典型请求：总量约 3.9 倍原始上下文。
        let base = usage(1_114, 23_463, 48_773, 78);
        let raw = raw_input(24_650, 78);
        for seed in 0..64 {
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    seed,
                    ..input(shaping(0.8, 1024, 1.0), raw)
                },
            );
            assert!(sum(shaped) >= sum(base), "seed {seed}");
            assert!(hit_ratio(shaped) >= 0.8 - 1e-6, "seed {seed}: {shaped:?}");
            assert!(
                shaped.cache_creation_input_tokens >= 1024,
                "writes kept: {shaped:?}"
            );
            assert!(
                sonnet_pricing().estimate(shaped) >= sonnet_pricing().estimate(raw) * (1.0 - 1e-9)
            );
            assert_eq!(
                shaped.cache_creation_5m_input_tokens + shaped.cache_creation_1h_input_tokens,
                shaped.cache_creation_input_tokens
            );
        }
    }

    #[test]
    fn hit_shaping_lowers_ratio_instead_of_losing_money() {
        // 总量只有 1 倍原始上下文时，90% 读取必然亏损，降到不亏损的最大占比。
        let base = usage(3_000, 20_000, 7_000, 10);
        let raw = raw_input(30_000, 10);
        let shaped = shape_cache_hit_usage(base, input(shaping(0.9, 1024, 1.0), raw));
        assert!(sum(shaped) >= 30_000);
        assert!(sonnet_pricing().estimate(shaped) >= sonnet_pricing().estimate(raw) * (1.0 - 1e-9));
        assert!(hit_ratio(shaped) >= 0.9 - 1e-6, "{shaped:?}");

        // 读取触及最终上限时，以计费下限为准，命中率可以低于目标。
        let shaped = shape_cache_hit_usage(
            base,
            CacheHitShapingInput {
                max_cache_read_tokens: 25_000,
                ..input(shaping(0.9, 1024, 1.0), raw)
            },
        );
        assert!(shaped.cache_read_input_tokens <= 25_000);
        assert!(sonnet_pricing().estimate(shaped) >= sonnet_pricing().estimate(raw) * (1.0 - 1e-9));
        assert!(hit_ratio(shaped) < 0.9);

        // 关闭计费下限时按目标值走。
        let shaped = shape_cache_hit_usage(base, input(shaping(0.9, 1024, 0.0), raw));
        assert!(hit_ratio(shaped) >= 0.9 - 1e-6);
    }

    #[test]
    fn hit_shaping_never_writes_when_creation_control_suppresses() {
        // 写入被 creation control 拦下的请求：最终写入必须为 0，计费仍不亏损。
        for (base, raw_tokens) in [
            (usage(3_599, 112_215, 0, 64), 29_836),
            (usage(20_000, 23_695, 4_298, 64), 27_410),
            (usage(1_114, 23_463, 48_773, 64), 24_650),
        ] {
            let raw = raw_input(raw_tokens, 64);
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    creation_allowed: false,
                    ..input(shaping(0.9, 1024, 1.0), raw)
                },
            );
            assert_eq!(
                shaped.cache_creation_input_tokens, 0,
                "{base:?} -> {shaped:?}"
            );
            assert!(
                sonnet_pricing().estimate(shaped) >= sonnet_pricing().estimate(raw) * (1.0 - 1e-9),
                "{base:?} -> {shaped:?}"
            );
        }
    }

    #[test]
    fn hit_shaping_does_not_invent_reads_without_reusable_prefix() {
        let base = usage(3_971, 0, 92_521, 101);
        let raw = raw_input(24_865, 101);
        let shaped = shape_cache_hit_usage(
            base,
            CacheHitShapingInput {
                has_reusable_prefix: false,
                ..input(shaping(0.9, 1024, 1.0), raw)
            },
        );
        assert_eq!(shaped.cache_read_input_tokens, 0);
        assert_eq!(shaped.cache_creation_input_tokens, 92_521);
    }

    #[test]
    fn hit_shaping_raises_small_cache_values() {
        for creation in [1, 6, 179, 1_023] {
            let base = usage(4_000, 90_000, creation, 9);
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    has_reusable_prefix: false,
                    ..input(shaping(0.0, 1024, 0.0), raw_input(10_000, 9))
                },
            );
            assert_eq!(
                shaped.cache_creation_input_tokens, 1024,
                "creation {creation}"
            );
        }
        let base = usage(5_000, 300, 0, 9);
        let shaped = shape_cache_hit_usage(
            base,
            CacheHitShapingInput {
                has_reusable_prefix: false,
                ..input(shaping(0.0, 1024, 0.0), raw_input(5_000, 9))
            },
        );
        assert_eq!(shaped.cache_read_input_tokens, 1024);
    }

    #[test]
    fn hit_shaping_never_outputs_small_values_or_loses_money() {
        let mut state = 0x1234_u64;
        for _ in 0..5_000 {
            state = splitmix64(state);
            let raw_tokens = ((splitmix64(state ^ 3) % 150_000) + 2) as i32;
            let scale = 1.0 + (state % 300) as f64 / 100.0;
            let total = ((raw_tokens as f64) * scale) as i32;
            let read = (splitmix64(state ^ 1) % (total as u64 + 1)) as i32
                * ((!state.is_multiple_of(3)) as i32);
            let creation = (splitmix64(state ^ 2) % ((total - read) as u64 + 1)) as i32;
            let inp = total - read - creation;
            let base = usage(inp, read, creation, 1);
            let target = (state % 100) as f64 / 100.0;
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    has_reusable_prefix: state.is_multiple_of(2),
                    creation_allowed: !state.is_multiple_of(5),
                    seed: state,
                    ..input(shaping(target, 1024, 1.0), raw_input(raw_tokens, 1))
                },
            );
            let r = shaped.cache_read_input_tokens;
            let c = shaped.cache_creation_input_tokens;
            if state.is_multiple_of(5) {
                assert_eq!(c, 0, "suppressed request wrote {c}: {base:?}");
            }
            assert!(r == 0 || r >= 1024, "read {r} from {base:?}");
            assert!(c == 0 || c >= 1024, "creation {c} from {base:?}");
            assert!(
                sonnet_pricing().estimate(shaped)
                    >= sonnet_pricing().estimate(raw_input(raw_tokens, 1)) * (1.0 - 1e-6),
                "loss: {base:?} -> {shaped:?} raw {raw_tokens}"
            );
        }
    }

    #[test]
    fn hit_shaping_read_multiplier_caps_reads_and_keeps_cost_floor() {
        let base = usage(1_114, 23_463, 48_773, 78);
        let raw = raw_input(24_650, 78);
        let policy = CacheHitShapingPolicy {
            max_read_multiplier: 4.0,
            ..shaping(0.95, 1024, 1.0)
        };
        let shaped = shape_cache_hit_usage(base, input(policy, raw));
        assert!(shaped.cache_read_input_tokens <= 98_600, "{shaped:?}");
        assert!(sonnet_pricing().estimate(shaped) >= sonnet_pricing().estimate(raw) * (1.0 - 1e-9));
        assert!(hit_ratio(shaped) < 0.95);

        // 0 表示不限制，可以达到目标。
        let shaped = shape_cache_hit_usage(base, input(shaping(0.95, 1024, 1.0), raw));
        assert!(hit_ratio(shaped) >= 0.95 - 1e-6);
    }

    #[test]
    fn hit_shaping_min_creation_ratio_raises_writes_when_allowed() {
        let base = usage(1_114, 23_463, 48_773, 78);
        let raw = raw_input(24_650, 78);
        let policy = CacheHitShapingPolicy {
            min_creation_ratio: 1.5,
            ..shaping(0.8, 1024, 1.0)
        };
        let shaped = shape_cache_hit_usage(base, input(policy, raw));
        assert!(shaped.cache_creation_input_tokens >= 36_975, "{shaped:?}");
        assert!(hit_ratio(shaped) >= 0.8 - 1e-6, "{shaped:?}");

        // 未放行写入时永远不产生写入：计费差额由 input 补足（允许超过 input 上限）。
        let base = usage(20_000, 148_206, 0, 64);
        let raw = raw_input(24_701, 64);
        let shaped = shape_cache_hit_usage(
            base,
            CacheHitShapingInput {
                creation_allowed: false,
                ..input(policy, raw)
            },
        );
        assert_eq!(shaped.cache_creation_input_tokens, 0, "{shaped:?}");
        assert!(sonnet_pricing().estimate(shaped) >= sonnet_pricing().estimate(raw) * (1.0 - 1e-9));

        // 未放行且计费已足够时不产生写入。
        let base = usage(3_599, 112_215, 0, 64);
        let shaped = shape_cache_hit_usage(
            base,
            CacheHitShapingInput {
                creation_allowed: false,
                ..input(policy, raw_input(2_000, 64))
            },
        );
        assert_eq!(shaped.cache_creation_input_tokens, 0);
    }

    #[test]
    fn hit_shaping_cost_floor_holds_when_creation_hits_final_cap() {
        // 现网 22:32 的超长上下文请求：原始输入 96.9 万，无可复用前缀，
        // 写入被最终上限（50 万减抖动）截断后计费只有原始的 0.61 倍。
        let opus = ModelPricing {
            tier_threshold_tokens: None,
            input_cost_per_token_above_threshold: None,
            output_cost_per_token_above_threshold: None,
            cache_read_input_token_cost_above_threshold: None,
            input_cost_per_token: 0.000005,
            output_cost_per_token: 0.000025,
            cache_creation_input_token_cost: 0.00000625,
            cache_creation_1h_input_token_cost: 0.0,
            cache_read_input_token_cost: 0.0000005,
        };
        let raw = raw_input(968_653, 1);
        let floor = opus.estimate(raw) * 0.8;
        let base = usage(20_000, 0, 457_678, 1);
        for creation_allowed in [true, false] {
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    has_reusable_prefix: false,
                    creation_allowed,
                    pricing: Some(opus),
                    max_cache_creation_tokens: 457_678,
                    ..input(shaping(0.9, 1024, 0.8), raw)
                },
            );
            assert!(
                opus.estimate(shaped) >= floor * (1.0 - 1e-9),
                "creation_allowed={creation_allowed}: {shaped:?}"
            );
            assert!(shaped.cache_creation_input_tokens <= 457_678, "{shaped:?}");
            if !creation_allowed {
                assert_eq!(shaped.cache_creation_input_tokens, 0, "{shaped:?}");
            }
            assert_eq!(shaped.cache_read_input_tokens, 0, "{shaped:?}");
        }
    }

    #[test]
    fn cost_floor_without_input_top_up_drops_the_remaining_gap() {
        // 同一个超长上下文请求，关闭"计费差额补入输入"：写入照常补到上限，
        // 剩余差额不再记入 input，计费低于下限。
        let opus = ModelPricing {
            tier_threshold_tokens: None,
            input_cost_per_token_above_threshold: None,
            output_cost_per_token_above_threshold: None,
            cache_read_input_token_cost_above_threshold: None,
            input_cost_per_token: 0.000005,
            output_cost_per_token: 0.000025,
            cache_creation_input_token_cost: 0.00000625,
            cache_creation_1h_input_token_cost: 0.0,
            cache_read_input_token_cost: 0.0000005,
        };
        let raw = raw_input(968_653, 1);
        let floor = opus.estimate(raw) * 0.8;
        let base = usage(20_000, 0, 400_000, 1);
        let policy = CacheHitShapingPolicy {
            cost_floor_top_up_input: false,
            ..shaping(0.9, 1024, 0.8)
        };
        for creation_allowed in [true, false] {
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    has_reusable_prefix: false,
                    creation_allowed,
                    pricing: Some(opus),
                    max_cache_creation_tokens: 457_678,
                    ..input(policy, raw)
                },
            );
            assert!(opus.estimate(shaped) < floor, "{shaped:?}");
            if creation_allowed {
                assert_eq!(shaped.input_tokens, 20_000, "{shaped:?}");
                assert_eq!(shaped.cache_creation_input_tokens, 457_678, "{shaped:?}");
            } else {
                // 未放行写入：写入并回 input（不是计费补差），不再额外补 input。
                assert_eq!(shaped.input_tokens, 420_000, "{shaped:?}");
                assert_eq!(shaped.cache_creation_input_tokens, 0, "{shaped:?}");
            }
        }
    }

    #[test]
    fn cost_floor_without_input_top_up_still_balances_within_the_total() {
        // 总量足够时先按计费下限分配（降低读取占比），结果与开启时一致。
        let base = usage(3_000, 20_000, 7_000, 10);
        let raw = raw_input(30_000, 10);
        let on = shape_cache_hit_usage(base, input(shaping(0.9, 1024, 1.0), raw));
        let off = shape_cache_hit_usage(
            base,
            input(
                CacheHitShapingPolicy {
                    cost_floor_top_up_input: false,
                    ..shaping(0.9, 1024, 1.0)
                },
                raw,
            ),
        );
        assert_eq!(on, off);
        assert!(sonnet_pricing().estimate(off) >= sonnet_pricing().estimate(raw) * (1.0 - 1e-9));
    }

    #[test]
    fn read_aware_cost_floor_without_input_top_up_stops_at_the_write_cap() {
        let raw = raw_input(30_000, 10);
        let base = usage(500, 2_000, 1_000, 10);
        let floor = sonnet_pricing().estimate(raw);
        for creation_allowed in [true, false] {
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    creation_allowed,
                    input_max_tokens: 500,
                    max_cache_creation_tokens: 4_000,
                    ..input(
                        CacheHitShapingPolicy {
                            read_aware_cost_floor: true,
                            cost_floor_top_up_input: false,
                            ..shaping(0.9, 1024, 1.0)
                        },
                        raw,
                    )
                },
            );
            assert!(sonnet_pricing().estimate(shaped) < floor, "{shaped:?}");
            assert!(shaped.input_tokens <= 500, "{shaped:?}");
            assert!(shaped.cache_creation_input_tokens <= 4_000, "{shaped:?}");
        }
    }

    #[test]
    fn cost_floor_top_up_input_defaults_on_and_round_trips() {
        let policy: CacheHitShapingPolicy =
            serde_json::from_value(serde_json::json!({ "enabled": true }))
                .expect("old config without the field");
        assert!(policy.cost_floor_top_up_input);
        assert!(CacheHitShapingPolicy::default().cost_floor_top_up_input);
        let policy: CacheHitShapingPolicy = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "costFloorTopUpInput": false
        }))
        .expect("new config");
        assert!(!policy.cost_floor_top_up_input);
        assert_eq!(
            serde_json::to_value(policy).unwrap()["costFloorTopUpInput"],
            serde_json::json!(false)
        );
    }

    fn read_aware(policy: CacheHitShapingPolicy) -> CacheHitShapingPolicy {
        CacheHitShapingPolicy {
            read_aware_cost_floor: true,
            cost_floor_top_up_input: true,
            ..policy
        }
    }

    fn opus_pricing() -> ModelPricing {
        ModelPricing {
            tier_threshold_tokens: None,
            input_cost_per_token_above_threshold: None,
            output_cost_per_token_above_threshold: None,
            cache_read_input_token_cost_above_threshold: None,
            input_cost_per_token: 0.000005,
            output_cost_per_token: 0.000025,
            cache_creation_input_token_cost: 0.00000625,
            cache_creation_1h_input_token_cost: 0.0,
            cache_read_input_token_cost: 0.0000005,
        }
    }

    /// 现网 /dfcache/minea 的 Claude Code 新会话第二条请求（2026-10-30 实测，原始输入约 2.8 万、
    /// 写入被 6 秒间隔拦下）：旧算法上报约 9.6 倍原始输入，计入读取后约 5 倍，命中率和
    /// 计费下限不变。
    #[test]
    fn read_aware_cost_floor_keeps_target_with_about_half_the_context() {
        let opus = opus_pricing();
        let policy = CacheHitShapingPolicy {
            ratio_jitter: 0.03,
            ..shaping(0.9, 1024, 1.0)
        };
        // 放大 2.05 倍后的本地模拟 usage：读取约等于放大后的前缀，写入被拦下。
        let base = usage(4_310, 53_870, 0, 27);
        for (raw_tokens, creation_allowed) in [(28_388, false), (28_359, false), (33_309, true)] {
            let raw = raw_input(raw_tokens, 27);
            let floor = opus.estimate(raw);
            for seed in 0..32 {
                let request = CacheHitShapingInput {
                    creation_allowed,
                    pricing: Some(opus),
                    seed,
                    ..input(policy, raw)
                };
                let old = shape_cache_hit_usage(base, request);
                let new = shape_cache_hit_usage(
                    base,
                    CacheHitShapingInput {
                        policy: read_aware(policy),
                        ..request
                    },
                );
                let label = format!("raw {raw_tokens} allowed {creation_allowed} seed {seed}");
                assert!(
                    opus.estimate(new) >= floor * (1.0 - 1e-9),
                    "{label}: {new:?}"
                );
                assert!(hit_ratio(new) >= 0.9 - 1e-6, "{label}: {new:?}");
                if !creation_allowed {
                    assert_eq!(new.cache_creation_input_tokens, 0, "{label}: {new:?}");
                }
                let old_ctx = f64::from(sum(old)) / f64::from(raw_tokens);
                let new_ctx = f64::from(sum(new)) / f64::from(raw_tokens);
                // 旧算法：非读取部分单独满足下限，再追加读取到目标命中率，上下文约为
                // 非读取部分的 1 / (1 - 命中率) 倍。拦写时非读取部分全是 input（约等于原始输入），
                // 放行时一部分是单价 1.25 倍的写入，非读取部分少一些。
                let old_min = if creation_allowed { 7.0 } else { 8.0 };
                assert!(old_ctx > old_min, "{label}: old {old_ctx:.2} {old:?}");
                // 命中率 r、读取单价是 input 的 q 倍时，只用 input 补足计费的最小上下文是
                // 原始输入 ÷ ((1 - r) + q·r)；放行写入时一部分记为写入（单价更高），上下文更小。
                let r = hit_ratio(new);
                let q = opus.cache_read_input_token_cost / opus.input_cost_per_token;
                let input_only_ctx = 1.0 / ((1.0 - r) + q * r);
                assert!(
                    new_ctx <= input_only_ctx * 1.01,
                    "{label}: new {new_ctx:.2} > minimum {input_only_ctx:.2} {new:?}"
                );
                assert!(
                    new_ctx < old_ctx * 0.65,
                    "{label}: new {new_ctx:.2} old {old_ctx:.2}"
                );
                // 没有多补：计费贴着下限，也不比旧算法多（旧算法多出的读取全是额外计费）。
                assert!(opus.estimate(new) <= floor * 1.005, "{label}: {new:?}");
                assert!(opus.estimate(new) <= opus.estimate(old) + 1e-9, "{label}");
            }
        }
    }

    /// 计入读取只改变计费不足时怎么补：计费本来就够、没有可复用前缀、整形关闭时结果和原来一样。
    #[test]
    fn read_aware_cost_floor_changes_nothing_when_the_floor_already_holds() {
        let opus = opus_pricing();
        let cases = [
            // 放大后总量足够：总量内按目标分配就不亏。
            (
                usage(1_114, 223_463, 148_773, 78),
                raw_input(24_650, 78),
                true,
            ),
            // 新会话第一条：没有可复用前缀，不做命中率整形。
            (usage(4_513, 0, 91_940, 64), raw_input(32_361, 64), false),
            // 计费下限关闭。
            (usage(3_000, 20_000, 7_000, 10), raw_input(30_000, 10), true),
        ];
        for (index, (base, raw, reusable)) in cases.into_iter().enumerate() {
            let min_cost = if index == 2 { 0.0 } else { 1.0 };
            for seed in 0..16 {
                let request = CacheHitShapingInput {
                    has_reusable_prefix: reusable,
                    pricing: Some(opus),
                    seed,
                    ..input(shaping(0.9, 1024, min_cost), raw)
                };
                let old = shape_cache_hit_usage(base, request);
                let new = shape_cache_hit_usage(
                    base,
                    CacheHitShapingInput {
                        policy: read_aware(request.policy),
                        ..request
                    },
                );
                assert_eq!(old, new, "case {index} seed {seed}");
            }
        }
    }

    /// 读取或写入顶到上限时：读取不超过上限，计费下限仍然成立，补不上的部分记为 input；
    /// 写入被拦下的请求永远不产生写入。随机输入覆盖各种组合。
    #[test]
    fn read_aware_cost_floor_holds_floor_and_caps_for_random_inputs() {
        let pricing = opus_pricing();
        let mut state = 0x5eed_u64;
        let mut checked = 0;
        for _ in 0..5_000 {
            state = splitmix64(state);
            let raw_tokens = ((splitmix64(state ^ 3) % 400_000) + 2) as i32;
            let scale = 1.0 + (state % 205) as f64 / 100.0;
            let total = ((raw_tokens as f64) * scale) as i32;
            let read = (splitmix64(state ^ 1) % (total as u64 + 1)) as i32;
            let creation = (splitmix64(state ^ 2) % ((total - read) as u64 + 1)) as i32;
            let base = usage(total - read - creation, read, creation, 1);
            let raw = raw_input(raw_tokens, 1);
            let read_cap = [0, 500_000, 120_000][(state % 3) as usize];
            let creation_cap = [0, 500_000, 40_000][((state >> 3) % 3) as usize];
            let multiplier = [0.0, 3.0, 5.0][((state >> 5) % 3) as usize];
            let creation_allowed = !state.is_multiple_of(4);
            let target = 0.5 + (state % 45) as f64 / 100.0;
            let request = CacheHitShapingInput {
                creation_allowed,
                pricing: Some(pricing),
                max_cache_read_tokens: read_cap,
                max_cache_creation_tokens: creation_cap,
                seed: state,
                ..input(
                    CacheHitShapingPolicy {
                        max_read_multiplier: multiplier,
                        ..shaping(target, 1024, 1.0)
                    },
                    raw,
                )
            };
            let old = shape_cache_hit_usage(base, request);
            let shaped = shape_cache_hit_usage(
                base,
                CacheHitShapingInput {
                    policy: read_aware(request.policy),
                    ..request
                },
            );
            let label = format!("{base:?} raw {raw_tokens} -> {shaped:?}");
            assert!(
                pricing.estimate(shaped) >= pricing.estimate(raw) * (1.0 - 1e-6),
                "loss: {label}"
            );
            let mut effective_read_cap = if read_cap > 0 { read_cap } else { i32::MAX };
            if multiplier > 0.0 {
                effective_read_cap =
                    effective_read_cap.min((f64::from(raw_tokens) * multiplier).round() as i32);
            }
            // 原始 usage 本身已超过上限时不压低，只检查整形没有把读取加到上限之外。
            if base.cache_read_input_tokens <= effective_read_cap {
                assert!(
                    shaped.cache_read_input_tokens <= effective_read_cap.max(1024),
                    "read cap {effective_read_cap}: {label}"
                );
                checked += 1;
            }
            if !creation_allowed {
                assert_eq!(shaped.cache_creation_input_tokens, 0, "suppressed: {label}");
            }
            // 读写最小值 1024 让位于更小的上限（例如原始输入只有 100 多 token、读取上限 3 倍），
            // 这是原有行为；新算法不能在旧算法之外多产生过小的值。
            let small = |value: i32| value > 0 && value < 1024;
            if small(shaped.cache_read_input_tokens) {
                assert!(
                    effective_read_cap < 1024 || small(old.cache_read_input_tokens),
                    "small read: {label}"
                );
            }
            if small(shaped.cache_creation_input_tokens) {
                assert!(
                    small(old.cache_creation_input_tokens),
                    "small creation: {label}"
                );
            }
        }
        assert!(checked > 1_000, "checked {checked}");
    }

    #[test]
    fn read_aware_cost_floor_round_trips_and_defaults_off() {
        let policy: CacheHitShapingPolicy = serde_json::from_value(serde_json::json!({
            "enabled": true
        }))
        .expect("old config without the field");
        assert!(!policy.read_aware_cost_floor);
        let policy: CacheHitShapingPolicy = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "readAwareCostFloor": true
        }))
        .expect("new config");
        assert!(policy.read_aware_cost_floor);
        assert_eq!(
            serde_json::to_value(policy).unwrap()["readAwareCostFloor"],
            serde_json::json!(true)
        );
        assert!(
            serde_json::from_value::<CacheHitShapingPolicy>(serde_json::json!({
                "readAwareCostFloor": "yes"
            }))
            .is_err()
        );
    }

    #[test]
    fn hit_shaping_disabled_is_identity() {
        let base = usage(10_000, 0, 6, 1);
        let shaped = shape_cache_hit_usage(
            base,
            input(CacheHitShapingPolicy::disabled(), raw_input(10_000, 1)),
        );
        assert_eq!(shaped, base);
    }

    #[test]
    fn amplified_growth_reports_full_amplified_creation() {
        // 前缀增长时，放大后的差额整体记为写入，写入保持较大量级。
        let simulation = CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
            PromptCacheUsage {
                cache_creation_input_tokens: 1_000,
                cache_read_input_tokens: 30_000,
                cache_creation_5m_input_tokens: 1_000,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: Some(0.99),
            },
            0.99,
            Some(CacheAmplification::new(3.0, 0, 0, 0, 3_000, 0)),
        )
        .unwrap();
        let usage = simulation.to_usage(31_400, 10);
        assert_eq!(usage.cache_read_input_tokens, 30_000);
        assert!(usage.cache_creation_input_tokens > 55_000, "{usage:?}");
    }

    #[test]
    fn cold_constraint_drops_read_and_keeps_total_within_raw() {
        // 现网 minea 首轮：真实 13_512，放大 + 整形后上报 read 351_618 / creation 1_735。
        let raw = raw_input(13_512, 678);
        let shaped = usage(9_427, 351_618, 1_735, 678);
        let cold = constrain_cold_cache_usage(shaped, raw, 20_000, 1_024);
        assert_eq!(cold.cache_read_input_tokens, 0);
        assert_eq!(cold.input_tokens, 9_427, "input sampling is preserved");
        assert_eq!(cold.cache_creation_input_tokens, 13_512 - 9_427);
        assert_eq!(sum(cold), 13_512);
        assert_eq!(cold.total_input_tokens, 13_512);
        assert_eq!(cold.output_tokens, 678, "output is untouched");
        assert_eq!(
            cold.cache_creation_5m_input_tokens + cold.cache_creation_1h_input_tokens,
            cold.cache_creation_input_tokens
        );
    }

    #[test]
    fn cold_constraint_caps_amplified_first_turn_creation() {
        // 本地复现的新会话 hi：真实 25_973，上报 input 3_929 + creation 98_970。
        let raw = raw_input(25_973, 107);
        let cold = constrain_cold_cache_usage(usage(3_929, 0, 98_970, 107), raw, 20_000, 1_024);
        assert_eq!(cold.input_tokens, 3_929);
        assert_eq!(cold.cache_creation_input_tokens, 25_973 - 3_929);
        assert_eq!(cold.cache_read_input_tokens, 0);
        assert_eq!(sum(cold), 25_973);
    }

    #[test]
    fn cold_constraint_moves_input_over_cap_into_creation() {
        let raw = raw_input(60_000, 10);
        let cold = constrain_cold_cache_usage(usage(60_000, 0, 5_000, 10), raw, 20_000, 1_024);
        assert_eq!(cold.input_tokens, 20_000);
        assert_eq!(cold.cache_creation_input_tokens, 40_000);
        assert_eq!(sum(cold), 60_000);
    }

    #[test]
    fn cold_constraint_without_creation_reports_raw_input() {
        // creation control 未放行写入：读取被清掉后全部记为 input，不超过真实总量。
        let raw = raw_input(30_000, 10);
        let cold = constrain_cold_cache_usage(usage(2_000, 400_000, 0, 10), raw, 20_000, 1_024);
        assert_eq!(cold.input_tokens, 30_000);
        assert_eq!(cold.cache_creation_input_tokens, 0);
        assert_eq!(cold.cache_read_input_tokens, 0);
    }

    #[test]
    fn cold_constraint_splits_creation_out_of_raw_input() {
        // reportedUsage.input 为 raw：input 已等于真实总量，写入从中拆出，不叠加在真实输入之外。
        let raw = raw_input(24_000, 10);
        let cold = constrain_cold_cache_usage(usage(24_000, 0, 70_389, 10), raw, 0, 1_024);
        assert_eq!(cold.input_tokens, 1);
        assert_eq!(cold.cache_creation_input_tokens, 23_999);
        let cold = constrain_cold_cache_usage(usage(24_000, 0, 5_000, 10), raw, 0, 1_024);
        assert_eq!(cold.input_tokens, 19_000);
        assert_eq!(cold.cache_creation_input_tokens, 5_000);
        assert_eq!(sum(cold), 24_000);
    }

    #[test]
    fn cold_constraint_merges_small_creation_into_input() {
        let raw = raw_input(10_000, 10);
        let cold = constrain_cold_cache_usage(usage(9_500, 0, 40_000, 10), raw, 0, 1_024);
        assert_eq!(cold.input_tokens, 10_000);
        assert_eq!(cold.cache_creation_input_tokens, 0);
    }

    #[test]
    fn cold_constraint_keeps_uncached_input_sampling() {
        // 原先没有缓存字段：只截到真实总量，不把 input 采样抬回真实值。
        let raw = raw_input(30_000, 10);
        let sampled = usage(1_200, 0, 0, 10);
        assert_eq!(
            constrain_cold_cache_usage(sampled, raw, 20_000, 1_024),
            normalize_shaped_cache_usage(sampled)
        );
        let over = constrain_cold_cache_usage(usage(45_000, 0, 0, 10), raw, 0, 0);
        assert_eq!(over.input_tokens, 30_000);
    }

    #[test]
    fn cold_constraint_preserves_upstream_metadata_cache() {
        // 上游 metadata 带回真实缓存时不做约束。
        let raw = usage(1_000, 50_000, 2_000, 10);
        let reported = usage(1_000, 50_000, 2_000, 10);
        assert_eq!(
            constrain_cold_cache_usage(reported, raw, 20_000, 1_024),
            reported
        );
    }

    #[test]
    fn cold_constraint_sweep_never_exceeds_raw_or_reports_read() {
        let mut state = 0x5eed_u64;
        for _ in 0..20_000 {
            state = splitmix64(state);
            let raw_total = 1 + (state % 900_000) as i32;
            let input = (splitmix64(state ^ 1) % 700_000) as i32;
            let read = (splitmix64(state ^ 2) % 700_000) as i32;
            let creation = (splitmix64(state ^ 3) % 700_000) as i32;
            let input_cap = (splitmix64(state ^ 4) % 40_000) as i32;
            let min_creation = (splitmix64(state ^ 5) % 4_096) as i32;
            let base = usage(input, read, creation, 7);
            let cold =
                constrain_cold_cache_usage(base, raw_input(raw_total, 7), input_cap, min_creation);
            assert_eq!(cold.cache_read_input_tokens, 0, "{base:?} -> {cold:?}");
            assert!(sum(cold) <= raw_total, "{raw_total} {base:?} -> {cold:?}");
            assert!(cold.input_tokens >= 1, "{base:?} -> {cold:?}");
            assert!(
                cold.cache_creation_input_tokens == 0
                    || cold.cache_creation_input_tokens >= min_creation,
                "{base:?} -> {cold:?}"
            );
            if cold.cache_creation_input_tokens > 0 {
                assert_eq!(sum(cold), raw_total, "{base:?} -> {cold:?}");
                if input_cap > 0 {
                    assert!(
                        cold.input_tokens <= input_cap.max(1),
                        "{base:?} -> {cold:?}"
                    );
                }
            }
            assert_eq!(cold.total_input_tokens, sum(cold));
            assert_eq!(
                cold.cache_creation_5m_input_tokens + cold.cache_creation_1h_input_tokens,
                cold.cache_creation_input_tokens
            );
        }
    }
}
