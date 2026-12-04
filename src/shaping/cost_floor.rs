use super::CacheUsage;
use super::projection::ExternalUsageProjectionContext;

pub(crate) fn effective_external_raw_usage_for_estimate_repair(
    raw: CacheUsage,
    request_input_tokens: i32,
    response_output_estimate: i32,
) -> CacheUsage {
    let request_input_tokens = request_input_tokens.max(0);
    let response_output_estimate = response_output_estimate.max(0);
    let raw_total = raw
        .input_tokens
        .max(0)
        .saturating_add(raw.cache_read_input_tokens.max(0))
        .saturating_add(raw.cache_creation_input_tokens.max(0));
    let raw_has_cache = raw.cache_read_input_tokens > 0 || raw.cache_creation_input_tokens > 0;
    let suspicious_small_input = !raw_has_cache
        && request_input_tokens >= 512
        && (raw_total <= 1 || i64::from(raw_total) * 20 < i64::from(request_input_tokens));

    if !suspicious_small_input && raw.output_tokens >= response_output_estimate {
        return raw;
    }

    let input_tokens = if suspicious_small_input {
        request_input_tokens.max(raw.input_tokens.max(0))
    } else {
        raw.input_tokens.max(0)
    };
    let output_tokens = raw.output_tokens.max(response_output_estimate);

    CacheUsage {
        total_input_tokens: input_tokens
            .saturating_add(raw.cache_read_input_tokens.max(0))
            .saturating_add(raw.cache_creation_input_tokens.max(0)),
        input_tokens,
        output_tokens,
        cache_creation_input_tokens: raw.cache_creation_input_tokens.max(0),
        cache_read_input_tokens: raw.cache_read_input_tokens.max(0),
        cache_creation_5m_input_tokens: raw.cache_creation_5m_input_tokens.max(0),
        cache_creation_1h_input_tokens: raw.cache_creation_1h_input_tokens.max(0),
    }
}

fn apply_account_usage_final_path_guards(
    usage: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> CacheUsage {
    let Some(policy) = projection.reported_policy.clone().map(|policy| {
        policy.with_cache_read_evidence(projection.capabilities, usage.cache_read_input_tokens > 0)
    }) else {
        return usage;
    };
    let usage = policy.apply_final_input_guard(usage);
    let usage = policy.apply_final_standard_cache_guards(usage);
    projection.normalize_cache_creation(policy.apply_final_output_guard_to_usage(usage))
}

/// `bounded_high_cache`：计费补偿之后按上下限收口（input 上限、最终读写上限、
/// 读取倍数上限、creation control 单次上限、读写最小值），收口之后不再改写。
/// creation control 未放行本次写入时最终写入为 0（计费补偿补上的写入也会被清掉）。
/// 其他策略原样返回。
///
/// 读取倍数上限的基准与本地链路一致，用本次请求的真实输入（`raw_input_tokens`），
/// 不用上游 usage（上游可能把放大后的缓存写入计入总量）。
pub(crate) fn apply_account_bounded_final_caps(
    usage: CacheUsage,
    controlled: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> CacheUsage {
    if !projection.bounded_final_caps {
        return usage;
    }
    let raw = CacheUsage {
        total_input_tokens: projection.raw_input_tokens.max(0),
        input_tokens: projection.raw_input_tokens.max(0),
        output_tokens: usage.output_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    };
    let reported_policy = projection.reported_policy.as_ref();
    let (max_cache_read_tokens, max_cache_creation_tokens) = reported_policy
        .map(|policy| policy.final_cache_caps(usage))
        .unwrap_or((0, 0));
    let creation_control = projection.prompt_cache_creation_control.normalized();
    // 与投影里 creation control 的调用条件一致：只有实际经过频次控制时才可能拦下写入。
    let controls_creation = projection.capabilities.has_cache_creation
        && creation_control.enabled
        && projection.cache_state_enabled
        && projection.reported_policy.is_some();
    let input = crate::shaping::bounded::BoundedShapingInput {
        policy: projection.cache_hit_shaping_policy,
        has_reusable_prefix: usage.cache_read_input_tokens > 0,
        creation_allowed: projection.capabilities.has_cache_creation
            && (!controls_creation || controlled.cache_creation_input_tokens > 0),
        raw,
        pricing: None,
        input_max_tokens: reported_policy
            .map(|policy| policy.reported_input_max_tokens())
            .unwrap_or(0),
        max_cache_read_tokens,
        max_cache_creation_tokens,
        max_creation_event_tokens: if controls_creation {
            creation_control.max_creation_tokens_per_event.max(0)
        } else {
            0
        },
        carried_cost_deficit_usd: 0.0,
        seed: projection.bounded_seed,
    };
    projection.normalize_cache_creation(crate::shaping::bounded::enforce_bounded_usage(
        usage, &input,
    ))
}

pub(crate) fn apply_account_usage_cost_floor(
    reported: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> CacheUsage {
    let reported = projection.normalize_cache_creation(reported);
    let raw = projection.normalize_cache_creation(raw);
    if !projection.cost_floor_enabled {
        return reported;
    }

    let raw_estimate = projection.pricing_catalog.estimate_for_platform(
        projection.platform,
        &projection.model,
        raw,
    );
    let reported_estimate = projection.pricing_catalog.estimate_for_platform(
        projection.platform,
        &projection.model,
        reported,
    );
    if !raw_estimate.available || !reported_estimate.available {
        return reported;
    }

    let target_cost = external_usage_cost_floor_target_cost(
        raw_estimate.cost_usd,
        projection.cost_floor_margin_percent,
    );
    let current_cost = reported_estimate.cost_usd.max(0.0);
    if current_cost + f64::EPSILON >= target_cost {
        return reported;
    }

    let mut candidate = reported;
    let raw_has_cache_creation =
        projection.capabilities.has_cache_creation && raw.cache_creation_input_tokens > 0;
    let raw_has_cache_read = raw.cache_read_input_tokens > 0;
    if external_usage_cache_repair_allowed(projection)
        && (raw_has_cache_creation || raw_has_cache_read)
    {
        if raw_has_cache_creation {
            candidate = repair_external_usage_cost_floor_field(
                candidate,
                raw,
                projection,
                target_cost,
                ExternalUsageRepairField::CacheCreation,
            );
            if external_usage_cost_covers(candidate, projection, target_cost) {
                return candidate;
            }
        }
        candidate = repair_external_usage_cost_floor_field(
            candidate,
            raw,
            projection,
            target_cost,
            ExternalUsageRepairField::CacheRead,
        );
        if !projection.capabilities.has_cache_creation {
            candidate = repair_external_usage_cost_floor_field(
                candidate,
                raw,
                projection,
                target_cost,
                ExternalUsageRepairField::Input,
            );
        }
        return external_usage_best_improved_candidate(
            reported,
            candidate,
            projection,
            current_cost,
        );
    }

    if projection.capabilities.has_cache_creation && (raw_has_cache_creation || raw_has_cache_read)
    {
        return reported;
    }

    candidate = repair_external_usage_cost_floor_field(
        candidate,
        raw,
        projection,
        target_cost,
        ExternalUsageRepairField::Input,
    );
    external_usage_best_improved_candidate(reported, candidate, projection, current_cost)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalUsageRepairField {
    Input,
    CacheCreation,
    CacheRead,
}

fn external_usage_cost_floor_target_cost(raw_cost_usd: f64, margin_percent: u32) -> f64 {
    let margin_percent = margin_percent.min(200) as f64;
    raw_cost_usd.max(0.0) * (1.0 + margin_percent / 100.0)
}

fn external_usage_cache_repair_allowed(projection: &ExternalUsageProjectionContext) -> bool {
    projection.cache_state_enabled && projection.reported_policy.is_some()
}

fn repair_external_usage_cost_floor_field(
    usage: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    target_cost: f64,
    field: ExternalUsageRepairField,
) -> CacheUsage {
    let current_cost = match external_usage_cost_usd(usage, projection) {
        Some(cost) => cost,
        None => return usage,
    };
    if current_cost + f64::EPSILON >= target_cost {
        return usage;
    }

    let Some(unit_cost) = external_usage_effective_repair_unit_cost(usage, raw, projection, field)
        .or_else(|| external_usage_repair_unit_cost(usage, raw, projection, field))
        .filter(|cost| *cost > 0.0 && cost.is_finite())
    else {
        return usage;
    };

    // Repair each field at most once, then re-apply path guards. This keeps the
    // compensation bounded by the route policy instead of repeatedly chasing a
    // target through jittered caps.
    let missing_cost = target_cost - current_cost;
    let repair_tokens = (missing_cost / unit_cost)
        .ceil()
        .clamp(1.0, i32::MAX as f64) as i32;
    let candidate = apply_account_usage_final_path_guards(
        projection.normalize_cache_creation(add_external_usage_repair_tokens(
            usage,
            raw,
            repair_tokens,
            field,
        )),
        projection,
    );
    external_usage_best_improved_candidate(usage, candidate, projection, current_cost)
}

fn external_usage_cost_covers(
    usage: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    target_cost: f64,
) -> bool {
    external_usage_cost_usd(usage, projection)
        .map(|cost| cost + f64::EPSILON >= target_cost)
        .unwrap_or(false)
}

fn external_usage_best_improved_candidate(
    base: CacheUsage,
    candidate: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    base_cost: f64,
) -> CacheUsage {
    let Some(candidate_cost) = external_usage_cost_usd(candidate, projection) else {
        return base;
    };
    if candidate_cost <= base_cost + f64::EPSILON {
        return base;
    }
    candidate
}

fn external_usage_cost_usd(
    usage: CacheUsage,
    projection: &ExternalUsageProjectionContext,
) -> Option<f64> {
    let estimate = projection.pricing_catalog.estimate_for_platform(
        projection.platform,
        &projection.model,
        usage,
    );
    estimate.available.then_some(estimate.cost_usd.max(0.0))
}

fn add_external_usage_repair_tokens(
    usage: CacheUsage,
    raw: CacheUsage,
    tokens: i32,
    field: ExternalUsageRepairField,
) -> CacheUsage {
    match field {
        ExternalUsageRepairField::Input => add_input_repair_tokens(usage, tokens),
        ExternalUsageRepairField::CacheCreation => {
            add_cache_creation_repair_tokens(usage, raw, tokens)
        }
        ExternalUsageRepairField::CacheRead => add_cache_read_repair_tokens(usage, tokens),
    }
}

fn add_input_repair_tokens(mut usage: CacheUsage, tokens: i32) -> CacheUsage {
    usage.input_tokens = usage.input_tokens.max(0).saturating_add(tokens.max(0));
    update_usage_total_input_tokens(&mut usage);
    usage
}

fn add_cache_read_repair_tokens(mut usage: CacheUsage, tokens: i32) -> CacheUsage {
    usage.cache_read_input_tokens = usage
        .cache_read_input_tokens
        .max(0)
        .saturating_add(tokens.max(0));
    update_usage_total_input_tokens(&mut usage);
    usage
}

fn add_cache_creation_repair_tokens(
    mut usage: CacheUsage,
    raw: CacheUsage,
    tokens: i32,
) -> CacheUsage {
    let tokens = tokens.max(0);
    usage.cache_creation_input_tokens = usage
        .cache_creation_input_tokens
        .max(0)
        .saturating_add(tokens);
    let (additional_5m, additional_1h) = split_cache_creation_repair_tokens(tokens, raw);
    usage.cache_creation_5m_input_tokens = usage
        .cache_creation_5m_input_tokens
        .max(0)
        .saturating_add(additional_5m)
        .min(usage.cache_creation_input_tokens);
    usage.cache_creation_1h_input_tokens = usage
        .cache_creation_1h_input_tokens
        .max(0)
        .saturating_add(additional_1h)
        .min(
            usage
                .cache_creation_input_tokens
                .saturating_sub(usage.cache_creation_5m_input_tokens),
        );
    update_usage_total_input_tokens(&mut usage);
    usage
}

fn split_cache_creation_repair_tokens(tokens: i32, raw: CacheUsage) -> (i32, i32) {
    let tokens = tokens.max(0);
    if tokens == 0 {
        return (0, 0);
    }
    let raw_5m = raw.cache_creation_5m_input_tokens.max(0);
    let raw_1h = raw.cache_creation_1h_input_tokens.max(0);
    let raw_split_total = raw_5m.saturating_add(raw_1h);
    if raw_split_total <= 0 {
        return (tokens, 0);
    }
    let one_hour =
        ((tokens as i64 * raw_1h as i64) + (raw_split_total as i64 / 2)) / raw_split_total as i64;
    let one_hour = one_hour.clamp(0, tokens as i64) as i32;
    (tokens.saturating_sub(one_hour), one_hour)
}

fn update_usage_total_input_tokens(usage: &mut CacheUsage) {
    usage.total_input_tokens = usage
        .input_tokens
        .max(0)
        .saturating_add(usage.cache_read_input_tokens.max(0))
        .saturating_add(usage.cache_creation_input_tokens.max(0));
}

fn external_usage_effective_repair_unit_cost(
    usage: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    field: ExternalUsageRepairField,
) -> Option<f64> {
    let base = projection.pricing_catalog.estimate_for_platform(
        projection.platform,
        &projection.model,
        usage,
    );
    if !base.available {
        return None;
    }

    let next = apply_account_usage_final_path_guards(
        projection.normalize_cache_creation(add_external_usage_repair_tokens(usage, raw, 1, field)),
        projection,
    );
    let estimate = projection.pricing_catalog.estimate_for_platform(
        projection.platform,
        &projection.model,
        next,
    );
    if !estimate.available {
        return None;
    }
    let delta = estimate.cost_usd - base.cost_usd;
    (delta > 0.0 && delta.is_finite()).then_some(delta)
}

fn external_usage_repair_unit_cost(
    usage: CacheUsage,
    raw: CacheUsage,
    projection: &ExternalUsageProjectionContext,
    field: ExternalUsageRepairField,
) -> Option<f64> {
    let base = projection.pricing_catalog.estimate_for_platform(
        projection.platform,
        &projection.model,
        usage,
    );
    if !base.available {
        return None;
    }

    let next = add_external_usage_repair_tokens(usage, raw, 1, field);
    let estimate = projection.pricing_catalog.estimate_for_platform(
        projection.platform,
        &projection.model,
        next,
    );
    if !estimate.available {
        return None;
    }
    Some((estimate.cost_usd - base.cost_usd).max(0.0))
}

pub(crate) trait AccountUsageUplift {
    fn with_account_usage_uplift(self, percent: u32) -> Self;
    fn with_account_output_uplift(self, min_tokens: i32, percent: u32) -> Self;
}

impl AccountUsageUplift for CacheUsage {
    fn with_account_usage_uplift(self, percent: u32) -> Self {
        let percent = percent.min(200);
        if percent == 0 {
            return self;
        }

        let cache_read_input_tokens = uplift_tokens(self.cache_read_input_tokens.max(0), percent);
        let cache_creation_input_tokens =
            uplift_tokens(self.cache_creation_input_tokens.max(0), percent);
        let (cache_creation_5m_input_tokens, cache_creation_1h_input_tokens) =
            uplift_cache_creation_breakdown(
                self.cache_creation_5m_input_tokens,
                self.cache_creation_1h_input_tokens,
                cache_creation_input_tokens,
            );

        Self {
            total_input_tokens: self
                .input_tokens
                .max(0)
                .saturating_add(cache_read_input_tokens)
                .saturating_add(cache_creation_input_tokens),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_creation_input_tokens,
            cache_read_input_tokens,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
        }
    }

    fn with_account_output_uplift(self, min_tokens: i32, percent: u32) -> Self {
        let percent = percent.min(200);
        let min_tokens = min_tokens.max(0);
        if percent == 0 || min_tokens == 0 || self.output_tokens < min_tokens {
            return self;
        }

        Self {
            output_tokens: uplift_tokens(self.output_tokens.max(0), percent),
            ..self
        }
    }
}

pub(crate) fn uplift_tokens(tokens: i32, percent: u32) -> i32 {
    if tokens <= 0 || percent == 0 {
        return tokens.max(0);
    }
    let numerator = tokens as i64 * (100 + percent.min(200)) as i64;
    ((numerator + 99) / 100).clamp(0, i32::MAX as i64) as i32
}

fn uplift_cache_creation_breakdown(
    base_5m: i32,
    base_1h: i32,
    cache_creation_input_tokens: i32,
) -> (i32, i32) {
    let cache_creation_input_tokens = cache_creation_input_tokens.max(0);
    if cache_creation_input_tokens == 0 {
        return (0, 0);
    }
    let base_5m = base_5m.max(0);
    let base_1h = base_1h.max(0);
    let base_total = base_5m.saturating_add(base_1h);
    if base_total == 0 {
        return (cache_creation_input_tokens, 0);
    }
    let five_min = ((cache_creation_input_tokens as i64 * base_5m as i64)
        + (base_total as i64 / 2))
        / base_total as i64;
    let five_min = five_min.clamp(0, cache_creation_input_tokens as i64) as i32;
    let one_hour = cache_creation_input_tokens.saturating_sub(five_min);
    (five_min, one_hour)
}
