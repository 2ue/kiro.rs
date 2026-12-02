use super::hit_shaping::normalize_cache_usage_breakdown;
use super::reported::{cap_cache_creation_breakdown, splitmix64};
use super::tracker::PromptCacheUsage;
use super::{CacheUsage, UpstreamUsage};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheAmplification {
    pub token_scale: f64,
    pub max_simulated_input_tokens: i32,
    pub cap_jitter_min_tokens: i32,
    pub cap_jitter_max_tokens: i32,
    pub scale_min_input_tokens: i32,
    pub jitter_seed: u64,
}

impl CacheAmplification {
    const MAX_TOKEN_SCALE: f64 = 3.0;

    pub fn new(
        token_scale: f64,
        max_simulated_input_tokens: i32,
        cap_jitter_min_tokens: i32,
        cap_jitter_max_tokens: i32,
        scale_min_input_tokens: i32,
        jitter_seed: u64,
    ) -> Self {
        let token_scale = if token_scale.is_finite() && token_scale > 0.0 {
            token_scale.clamp(1.0, Self::MAX_TOKEN_SCALE)
        } else {
            1.0
        };
        let mut cap_jitter_min_tokens = cap_jitter_min_tokens.max(0);
        let mut cap_jitter_max_tokens = cap_jitter_max_tokens.max(0);
        if cap_jitter_min_tokens > cap_jitter_max_tokens {
            std::mem::swap(&mut cap_jitter_min_tokens, &mut cap_jitter_max_tokens);
        }

        Self {
            token_scale,
            max_simulated_input_tokens: max_simulated_input_tokens.max(0),
            cap_jitter_min_tokens,
            cap_jitter_max_tokens,
            scale_min_input_tokens: scale_min_input_tokens.max(0),
            jitter_seed,
        }
    }

    pub fn apply(self, base_total_input_tokens: i32) -> i32 {
        let base_total_input_tokens = base_total_input_tokens.max(0);
        if base_total_input_tokens <= 1 || base_total_input_tokens < self.scale_min_input_tokens {
            return base_total_input_tokens;
        }

        let scaled_total = ((base_total_input_tokens as f64) * self.token_scale).round() as i32;
        let scaled_total = scaled_total.max(base_total_input_tokens);
        if self.max_simulated_input_tokens <= 1 {
            return scaled_total;
        }
        if scaled_total <= self.max_simulated_input_tokens {
            return scaled_total;
        }

        let jitter = self.cap_jitter();
        let soft_cap = self
            .max_simulated_input_tokens
            .saturating_sub(jitter)
            .clamp(1, self.max_simulated_input_tokens);
        scaled_total.min(soft_cap)
    }

    fn cap_jitter(self) -> i32 {
        if self.cap_jitter_max_tokens <= 0 || self.max_simulated_input_tokens <= 1 {
            return 0;
        }

        let cap_relative_max = ((self.max_simulated_input_tokens as f64) * 0.08).round() as i32;
        let max_jitter = self
            .cap_jitter_max_tokens
            .min(cap_relative_max)
            .min(self.max_simulated_input_tokens.saturating_sub(1))
            .max(0);
        if max_jitter <= 0 {
            return 0;
        }

        let min_jitter = self.cap_jitter_min_tokens.min(max_jitter).max(0);
        let range = (max_jitter - min_jitter + 1) as u64;
        min_jitter + (self.jitter_seed % range) as i32
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CacheSimulation {
    pub cache_creation_input_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
    pub target_cache_ratio: Option<f64>,
    pub amplification: Option<CacheAmplification>,
    pub split_cached_input: bool,
    pub split_input_min_tokens: i32,
    pub split_input_max_tokens: i32,
    pub split_input_jitter_seed: u64,
}

impl CacheSimulation {
    pub fn is_empty(self) -> bool {
        self.cache_creation_input_tokens <= 0 && self.cache_read_input_tokens <= 0
    }

    pub fn from_prompt_cache(usage: PromptCacheUsage) -> Option<Self> {
        let simulation = Self {
            cache_creation_input_tokens: usage.cache_creation_input_tokens.max(0),
            cache_read_input_tokens: usage.cache_read_input_tokens.max(0),
            cache_creation_5m_input_tokens: usage.cache_creation_5m_input_tokens.max(0),
            cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens.max(0),
            target_cache_ratio: usage.effective_cache_ratio,
            amplification: None,
            split_cached_input: false,
            split_input_min_tokens: 0,
            split_input_max_tokens: 0,
            split_input_jitter_seed: 0,
        };
        (!simulation.is_empty()).then_some(simulation)
    }

    pub fn from_prompt_cache_split_input(usage: PromptCacheUsage) -> Option<Self> {
        let mut simulation = Self::from_prompt_cache(usage)?;
        simulation.split_cached_input = true;
        Some(simulation)
    }

    pub fn from_prompt_cache_split_input_with_reported_input_range(
        usage: PromptCacheUsage,
        min_tokens: i32,
        max_tokens: i32,
        jitter_seed: u64,
    ) -> Option<Self> {
        let mut simulation = Self::from_prompt_cache_split_input(usage)?;
        let min_tokens = min_tokens.max(0);
        let max_tokens = max_tokens.max(0);
        simulation.split_input_min_tokens = if max_tokens > 0 {
            min_tokens.min(max_tokens)
        } else {
            min_tokens
        };
        simulation.split_input_max_tokens = max_tokens;
        simulation.split_input_jitter_seed = jitter_seed;
        Some(simulation)
    }

    pub fn from_prompt_cache_with_ratio(
        usage: PromptCacheUsage,
        target_cache_ratio: f64,
    ) -> Option<Self> {
        let mut simulation = Self::from_prompt_cache(usage)?;
        simulation.target_cache_ratio = usage.effective_cache_ratio.or(Some(target_cache_ratio));
        Some(simulation)
    }

    pub fn from_prompt_cache_with_ratio_and_amplification(
        usage: PromptCacheUsage,
        target_cache_ratio: f64,
        amplification: Option<CacheAmplification>,
    ) -> Option<Self> {
        let mut simulation = Self::from_prompt_cache_with_ratio(usage, target_cache_ratio)?;
        simulation.amplification = amplification;
        Some(simulation)
    }

    pub fn to_usage(self, total_input_tokens: i32, output_tokens: i32) -> CacheUsage {
        let raw_input_tokens = total_input_tokens.max(0);
        let cache_basis_tokens = self
            .amplification
            .map(|amplification| amplification.apply(raw_input_tokens))
            .unwrap_or(raw_input_tokens);
        if self.split_cached_input {
            if let Some(covered_ratio) = self.target_cache_ratio {
                let usage = self.to_split_ratio_usage(
                    raw_input_tokens,
                    cache_basis_tokens,
                    output_tokens,
                    covered_ratio,
                );
                return self.apply_split_input_range(usage);
            }
        }
        if let Some(target_ratio) = self.target_cache_ratio {
            return self.to_target_ratio_usage(
                raw_input_tokens,
                cache_basis_tokens,
                output_tokens,
                target_ratio,
            );
        }
        let mut cache_creation_input_tokens = self.cache_creation_input_tokens.max(0);
        let mut cache_read_input_tokens = self.cache_read_input_tokens.max(0);
        let cached_total = cache_creation_input_tokens.saturating_add(cache_read_input_tokens);

        if cached_total > cache_basis_tokens {
            let mut overflow = cached_total - cache_basis_tokens;
            let read_reduction = cache_read_input_tokens.min(overflow);
            cache_read_input_tokens -= read_reduction;
            overflow -= read_reduction;
            cache_creation_input_tokens = cache_creation_input_tokens.saturating_sub(overflow);
        }

        let cache_creation_5m_input_tokens = self
            .cache_creation_5m_input_tokens
            .max(0)
            .min(cache_creation_input_tokens);
        let cache_creation_1h_input_tokens = self
            .cache_creation_1h_input_tokens
            .max(0)
            .min(cache_creation_input_tokens.saturating_sub(cache_creation_5m_input_tokens));
        let capped_cached_total =
            cache_creation_input_tokens.saturating_add(cache_read_input_tokens);
        let input_tokens = if self.split_cached_input {
            raw_input_tokens.saturating_sub(capped_cached_total).max(0)
        } else {
            raw_input_tokens
        };
        let total_input_tokens = if self.split_cached_input {
            raw_input_tokens
        } else {
            raw_input_tokens
                .saturating_add(cache_creation_input_tokens)
                .saturating_add(cache_read_input_tokens)
        };

        let usage = CacheUsage {
            total_input_tokens,
            input_tokens,
            output_tokens: output_tokens.max(0),
            cache_creation_input_tokens,
            cache_read_input_tokens,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
        };
        if self.split_cached_input {
            self.apply_split_input_range(usage)
        } else {
            usage
        }
    }

    /// 按覆盖比例把输入拆成读写和 input。
    ///
    /// `cache_basis_tokens` 是放大后的总输入（未配置放大时等于真实总输入）：读写按放大后的
    /// 总量 × 覆盖比例计算，input 仍是真实的未覆盖部分，因此放大只增加读写，不改 input。
    fn to_split_ratio_usage(
        self,
        raw_input_tokens: i32,
        cache_basis_tokens: i32,
        output_tokens: i32,
        covered_ratio: f64,
    ) -> CacheUsage {
        let total_input_tokens = raw_input_tokens.max(0);
        if total_input_tokens <= 0 {
            return CacheUsage {
                total_input_tokens,
                input_tokens: total_input_tokens,
                output_tokens: output_tokens.max(0),
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
            };
        }

        let covered_ratio = covered_ratio.clamp(0.0, 1.0);
        let raw_cache_total = ((total_input_tokens as f64) * covered_ratio).round() as i32;
        let raw_cache_total = raw_cache_total.clamp(0, total_input_tokens);
        let cache_basis_tokens = cache_basis_tokens.max(total_input_tokens);
        let cache_total = if cache_basis_tokens > total_input_tokens {
            (((cache_basis_tokens as f64) * covered_ratio).round() as i32).max(raw_cache_total)
        } else {
            raw_cache_total
        };
        let raw_read = self.cache_read_input_tokens.max(0);
        let raw_creation = self.cache_creation_input_tokens.max(0);
        let raw_cached_total = raw_read.saturating_add(raw_creation);
        if raw_cached_total <= 0 || cache_total <= 0 {
            return CacheUsage {
                total_input_tokens,
                input_tokens: total_input_tokens,
                output_tokens: output_tokens.max(0),
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
            };
        }

        let cache_read_input_tokens =
            (((cache_total as f64) * (raw_read as f64 / raw_cached_total as f64)).round() as i32)
                .clamp(0, cache_total);
        let cache_creation_input_tokens = cache_total.saturating_sub(cache_read_input_tokens);
        let (mut cache_creation_5m_input_tokens, mut cache_creation_1h_input_tokens) =
            cap_cache_creation_breakdown(
                self.cache_creation_5m_input_tokens,
                self.cache_creation_1h_input_tokens,
                cache_creation_input_tokens,
            );
        // 放大后写入可能超过原 TTL 明细：多出的部分按已有归属补齐（只有 1h 时归入 1h，否则归入 5m），
        // 保证 5m + 1h == creation。
        let assigned =
            cache_creation_5m_input_tokens.saturating_add(cache_creation_1h_input_tokens);
        let remainder = cache_creation_input_tokens.saturating_sub(assigned).max(0);
        if remainder > 0 {
            if cache_creation_1h_input_tokens > 0 && cache_creation_5m_input_tokens == 0 {
                cache_creation_1h_input_tokens += remainder;
            } else {
                cache_creation_5m_input_tokens += remainder;
            }
        }

        let input_tokens = total_input_tokens.saturating_sub(raw_cache_total);
        CacheUsage {
            total_input_tokens: input_tokens
                .saturating_add(cache_read_input_tokens)
                .saturating_add(cache_creation_input_tokens),
            input_tokens,
            output_tokens: output_tokens.max(0),
            cache_creation_input_tokens,
            cache_read_input_tokens,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
        }
    }

    fn apply_split_input_range(self, mut usage: CacheUsage) -> CacheUsage {
        if !self.split_cached_input {
            return usage;
        }

        let total = usage.total_input_tokens.max(0);
        if total <= 0 {
            return usage;
        }

        let min_tokens = self.split_input_min_tokens.max(0).min(total);
        let max_tokens = if self.split_input_max_tokens > 0 {
            self.split_input_max_tokens.max(min_tokens).min(total)
        } else {
            total
        };
        if min_tokens <= 0 && self.split_input_max_tokens <= 0 {
            return usage;
        }

        usage.input_tokens = usage.input_tokens.max(0).min(total);
        usage.cache_read_input_tokens = usage.cache_read_input_tokens.max(0);
        usage.cache_creation_input_tokens = usage.cache_creation_input_tokens.max(0);

        let current_input = usage.input_tokens;
        if current_input >= min_tokens && current_input <= max_tokens {
            return normalize_cache_usage_breakdown(usage);
        }

        let target_input = self.split_input_range_target(usage, min_tokens, max_tokens);
        if target_input > current_input {
            let mut delta = target_input - current_input;
            let creation_reduction = usage.cache_creation_input_tokens.min(delta);
            usage.cache_creation_input_tokens -= creation_reduction;
            delta -= creation_reduction;
            let read_reduction = usage.cache_read_input_tokens.min(delta);
            usage.cache_read_input_tokens -= read_reduction;
            usage.input_tokens = total
                .saturating_sub(usage.cache_creation_input_tokens)
                .saturating_sub(usage.cache_read_input_tokens)
                .max(0);
        } else if target_input < current_input {
            let delta = current_input - target_input;
            usage.input_tokens = target_input;
            usage.cache_creation_input_tokens =
                usage.cache_creation_input_tokens.saturating_add(delta);
        }

        normalize_cache_usage_breakdown(usage)
    }

    fn split_input_range_target(self, usage: CacheUsage, min_tokens: i32, max_tokens: i32) -> i32 {
        let min_tokens = min_tokens.max(0);
        let max_tokens = max_tokens.max(min_tokens);
        if max_tokens <= min_tokens {
            return min_tokens;
        }

        let mut state = self.split_input_jitter_seed;
        for value in [
            usage.total_input_tokens,
            usage.input_tokens,
            usage.cache_creation_input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_5m_input_tokens,
            usage.cache_creation_1h_input_tokens,
        ] {
            state = splitmix64(state ^ value.max(0) as u64);
        }
        let span = (max_tokens - min_tokens + 1) as u64;
        min_tokens + (splitmix64(state ^ 0x6751_d5c4_88a2_c713) % span) as i32
    }

    fn to_target_ratio_usage(
        self,
        raw_input_tokens: i32,
        cache_basis_tokens: i32,
        output_tokens: i32,
        target_ratio: f64,
    ) -> CacheUsage {
        if raw_input_tokens <= 1 {
            return CacheUsage {
                total_input_tokens: raw_input_tokens,
                input_tokens: raw_input_tokens,
                output_tokens: output_tokens.max(0),
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
            };
        }

        let target_cached =
            ((cache_basis_tokens.max(0) as f64) * target_ratio.clamp(0.0, 0.99)).round() as i32;
        let target_cached = target_cached.max(0);
        let has_read = self.cache_read_input_tokens > 0;
        let has_creation = self.cache_creation_input_tokens > 0;

        let (cache_read_input_tokens, cache_creation_input_tokens) = match (has_read, has_creation)
        {
            (true, true) => {
                // 前缀增长时：读取取未放大的匹配量，放大后的差额整体记为写入。
                // 这样每次前缀变化都会产生较大的写入；命中率由最终 hitShaping 补读取保证。
                let read = self.cache_read_input_tokens.max(0).min(target_cached);
                (read, target_cached.saturating_sub(read))
            }
            (true, false) => (target_cached, 0),
            (false, true) => (0, target_cached),
            (false, false) => (0, 0),
        };

        let cache_creation_1h_input_tokens = if self.cache_creation_1h_input_tokens > 0 {
            cache_creation_input_tokens
        } else {
            0
        };
        let cache_creation_5m_input_tokens =
            cache_creation_input_tokens.saturating_sub(cache_creation_1h_input_tokens);

        CacheUsage {
            total_input_tokens: raw_input_tokens
                .saturating_add(cache_creation_input_tokens)
                .saturating_add(cache_read_input_tokens),
            input_tokens: raw_input_tokens,
            output_tokens: output_tokens.max(0),
            cache_creation_input_tokens,
            cache_read_input_tokens,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
        }
    }
}

#[cfg(test)]
pub fn build_usage_with_simulation(
    metadata_usage: Option<&UpstreamUsage>,
    total_input_tokens: i32,
    output_tokens: i32,
    simulation: Option<CacheSimulation>,
) -> CacheUsage {
    build_usage_with_simulation_policy(
        metadata_usage,
        total_input_tokens,
        output_tokens,
        simulation,
        false,
    )
}

pub fn build_usage_with_simulation_policy(
    metadata_usage: Option<&UpstreamUsage>,
    total_input_tokens: i32,
    output_tokens: i32,
    simulation: Option<CacheSimulation>,
    fill_zero_metadata_cache_from_simulation: bool,
) -> CacheUsage {
    if let Some(usage) = metadata_usage {
        let resolved =
            usage_from_upstream_or_estimate(Some(usage), total_input_tokens, output_tokens);
        if fill_zero_metadata_cache_from_simulation && metadata_cache_is_empty(usage) {
            if let Some(simulation) = simulation {
                let total_input_tokens = resolved.input_tokens.max(total_input_tokens.max(0));
                return simulation.to_usage(total_input_tokens, resolved.output_tokens);
            }
        }

        return resolved;
    }

    simulation
        .map(|usage| usage.to_usage(total_input_tokens, output_tokens))
        .unwrap_or(CacheUsage {
            total_input_tokens,
            input_tokens: total_input_tokens,
            output_tokens,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        })
}

pub fn usage_from_upstream_or_estimate(
    metadata_usage: Option<&UpstreamUsage>,
    input_tokens: i32,
    output_tokens: i32,
) -> CacheUsage {
    let estimated_total_input_tokens = input_tokens.max(0);
    let output_tokens = output_tokens.max(0);
    let Some(usage) = metadata_usage else {
        return CacheUsage {
            total_input_tokens: estimated_total_input_tokens,
            input_tokens: estimated_total_input_tokens,
            output_tokens,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
    };

    let output_tokens = if usage.output_tokens > 0 {
        usage.output_tokens
    } else {
        output_tokens
    };
    let cache_creation_input_tokens = usage.cache_creation_input_tokens.max(0);
    let cache_read_input_tokens = usage.cache_read_input_tokens.max(0);
    let cached_input_tokens = cache_creation_input_tokens.saturating_add(cache_read_input_tokens);
    let input_tokens = if usage.input_tokens > 0 {
        usage.input_tokens
    } else {
        estimated_total_input_tokens
            .saturating_sub(cached_input_tokens)
            .max(0)
    };

    CacheUsage {
        total_input_tokens: input_tokens
            .saturating_add(cache_creation_input_tokens)
            .saturating_add(cache_read_input_tokens),
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        cache_creation_5m_input_tokens: if usage.cache_creation_5m_input_tokens > 0
            || usage.cache_creation_1h_input_tokens > 0
        {
            usage.cache_creation_5m_input_tokens.max(0)
        } else {
            cache_creation_input_tokens
        },
        cache_creation_1h_input_tokens: usage.cache_creation_1h_input_tokens.max(0),
    }
}

pub fn metadata_usage_has_signal(usage: &UpstreamUsage) -> bool {
    usage.input_tokens > 0
        || usage.output_tokens > 0
        || usage.cache_read_input_tokens > 0
        || usage.cache_creation_input_tokens > 0
}

pub fn metadata_cache_is_empty(usage: &UpstreamUsage) -> bool {
    usage.cache_read_input_tokens <= 0 && usage.cache_creation_input_tokens <= 0
}

pub fn usage_has_cache(usage: &CacheUsage) -> bool {
    usage.cache_read_input_tokens > 0 || usage.cache_creation_input_tokens > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upstream_usage_preserves_ttl_split_and_clamps_estimated_uncached_input() {
        let upstream = UpstreamUsage {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 60,
            cache_creation_input_tokens: 40,
            cache_creation_5m_input_tokens: 10,
            cache_creation_1h_input_tokens: 30,
        };
        let usage = usage_from_upstream_or_estimate(Some(&upstream), 20, 7);
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(usage.total_input_tokens, 100);
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.cache_creation_5m_input_tokens, 10);
        assert_eq!(usage.cache_creation_1h_input_tokens, 30);
        let default_ttl = usage_from_upstream_or_estimate(
            Some(&UpstreamUsage {
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                ..upstream
            }),
            120,
            7,
        );
        assert_eq!(default_ttl.input_tokens, 20);
        assert_eq!(default_ttl.cache_creation_5m_input_tokens, 40);
        assert_eq!(default_ttl.cache_creation_1h_input_tokens, 0);
    }

    #[test]
    fn metadata_usage_takes_precedence_over_simulated_cache() {
        let metadata = UpstreamUsage {
            input_tokens: 1200,
            output_tokens: 900,

            cache_read_input_tokens: 180_000,
            cache_creation_input_tokens: 24_000,
            ..UpstreamUsage::default()
        };

        let usage = build_usage_with_simulation(Some(&metadata), 10_000, 5, None);

        assert_eq!(usage.total_input_tokens, 205_200);
        assert_eq!(usage.input_tokens, 1_200);
        assert_eq!(usage.output_tokens, 900);
        assert_eq!(usage.cache_read_input_tokens, 180_000);
        assert_eq!(usage.cache_creation_input_tokens, 24_000);
        assert_eq!(usage.billable_input_tokens(), 25_200);
    }

    #[test]
    fn high_cache_policy_fills_zero_metadata_cache_from_larger_local_total() {
        let metadata = UpstreamUsage {
            input_tokens: 50_000,
            output_tokens: 42,

            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            ..UpstreamUsage::default()
        };
        let simulation = CacheSimulation::from_prompt_cache_with_ratio(
            PromptCacheUsage {
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 95_000,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
        );

        let usage =
            build_usage_with_simulation_policy(Some(&metadata), 100_000, 7, simulation, true);

        assert_eq!(usage.total_input_tokens, 195_000);
        assert_eq!(usage.output_tokens, 42);
        assert_eq!(usage.cache_read_input_tokens, 95_000);
        assert_eq!(usage.cache_creation_input_tokens, 0);
        assert_eq!(usage.input_tokens, 100_000);
    }

    #[test]
    fn high_cache_policy_uses_local_totals_when_metadata_is_all_zero() {
        let metadata = UpstreamUsage {
            input_tokens: 0,
            output_tokens: 0,

            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            ..UpstreamUsage::default()
        };
        let simulation = CacheSimulation::from_prompt_cache_with_ratio(
            PromptCacheUsage {
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 95_000,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
        );

        let usage =
            build_usage_with_simulation_policy(Some(&metadata), 100_000, 123, simulation, true);

        assert_eq!(usage.total_input_tokens, 195_000);
        assert_eq!(usage.output_tokens, 123);
        assert_eq!(usage.cache_read_input_tokens, 95_000);
        assert_eq!(usage.input_tokens, 100_000);
    }

    #[test]
    fn all_zero_metadata_without_simulation_falls_back_to_local_estimates() {
        let metadata = UpstreamUsage::default();

        let usage = build_usage_with_simulation_policy(Some(&metadata), 4_096, 17, None, false);

        assert_eq!(usage.total_input_tokens, 4_096);
        assert_eq!(usage.input_tokens, 4_096);
        assert_eq!(usage.output_tokens, 17);
        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.cache_creation_input_tokens, 0);
        assert!(!metadata_usage_has_signal(&metadata));
    }

    #[test]
    fn partial_metadata_preserves_cache_and_falls_back_missing_fields() {
        let metadata = UpstreamUsage {
            input_tokens: 0,
            output_tokens: 0,

            cache_read_input_tokens: 1_500,
            cache_creation_input_tokens: 250,
            ..UpstreamUsage::default()
        };

        let usage = usage_from_upstream_or_estimate(Some(&metadata), 4_096, 17);

        assert_eq!(usage.total_input_tokens, 4_096);
        assert_eq!(usage.input_tokens, 2_346);
        assert_eq!(usage.output_tokens, 17);
        assert_eq!(usage.cache_read_input_tokens, 1_500);
        assert_eq!(usage.cache_creation_input_tokens, 250);
        assert!(metadata_usage_has_signal(&metadata));
    }

    #[test]
    fn partial_upstream_usage_preserves_reported_uncached_input() {
        let metadata = UpstreamUsage {
            input_tokens: 400,
            output_tokens: 100,

            cache_read_input_tokens: 1_200,
            cache_creation_input_tokens: 300,
            ..UpstreamUsage::default()
        };

        let usage = usage_from_upstream_or_estimate(Some(&metadata), 4_096, 17);

        assert_eq!(usage.total_input_tokens, 1_900);
        assert_eq!(usage.input_tokens, 400);
        assert_eq!(usage.output_tokens, 100);
        assert_eq!(usage.cache_read_input_tokens, 1_200);
        assert_eq!(usage.cache_creation_input_tokens, 300);
    }

    #[test]
    fn high_cache_policy_preserves_nonzero_metadata_cache() {
        let metadata = UpstreamUsage {
            input_tokens: 1200,
            output_tokens: 900,

            cache_read_input_tokens: 180_000,
            cache_creation_input_tokens: 24_000,
            ..UpstreamUsage::default()
        };
        let simulation = CacheSimulation::from_prompt_cache_with_ratio(
            PromptCacheUsage {
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 95_000,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
        );

        let usage =
            build_usage_with_simulation_policy(Some(&metadata), 250_000, 7, simulation, true);

        assert_eq!(usage.total_input_tokens, 205_200);
        assert_eq!(usage.input_tokens, 1_200);
        assert_eq!(usage.output_tokens, 900);
        assert_eq!(usage.cache_read_input_tokens, 180_000);
        assert_eq!(usage.cache_creation_input_tokens, 24_000);
    }

    #[test]
    fn target_ratio_simulation_scales_creation_to_final_input_total() {
        let simulation = CacheSimulation::from_prompt_cache_with_ratio(
            PromptCacheUsage {
                cache_creation_input_tokens: 95_000,
                cache_read_input_tokens: 0,
                cache_creation_5m_input_tokens: 95_000,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
        )
        .unwrap();

        let usage = simulation.to_usage(200_000, 10);

        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.cache_creation_input_tokens, 190_000);
        assert_eq!(usage.cache_creation_5m_input_tokens, 190_000);
        assert_eq!(usage.input_tokens, 200_000);
        assert_eq!(usage.total_input_tokens, 390_000);
    }

    #[test]
    fn prompt_cache_effective_ratio_overrides_configured_target() {
        let simulation = CacheSimulation::from_prompt_cache_with_ratio(
            PromptCacheUsage {
                cache_creation_input_tokens: 95_000,
                cache_read_input_tokens: 0,
                cache_creation_5m_input_tokens: 95_000,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: Some(0.9325),
            },
            0.95,
        )
        .unwrap();

        let usage = simulation.to_usage(200_000, 10);

        assert_eq!(usage.cache_creation_input_tokens, 186_500);
        assert_eq!(usage.input_tokens, 200_000);
        assert_eq!(usage.total_input_tokens, 386_500);
    }

    #[test]
    fn target_ratio_simulation_only_reports_read_after_tracker_match() {
        let creation_only = CacheSimulation::from_prompt_cache_with_ratio(
            PromptCacheUsage {
                cache_creation_input_tokens: 95_000,
                cache_read_input_tokens: 0,
                cache_creation_5m_input_tokens: 95_000,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
        )
        .unwrap()
        .to_usage(100_000, 1);
        assert_eq!(creation_only.cache_read_input_tokens, 0);
        assert_eq!(creation_only.cache_creation_input_tokens, 95_000);
        assert_eq!(creation_only.input_tokens, 100_000);
        assert_eq!(creation_only.total_input_tokens, 195_000);

        let read_match = CacheSimulation::from_prompt_cache_with_ratio(
            PromptCacheUsage {
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 95_000,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
        )
        .unwrap()
        .to_usage(100_000, 1);
        assert_eq!(read_match.cache_read_input_tokens, 95_000);
        assert_eq!(read_match.cache_creation_input_tokens, 0);
        assert_eq!(read_match.input_tokens, 100_000);
        assert_eq!(read_match.total_input_tokens, 195_000);
    }

    #[test]
    fn split_input_prompt_cache_simulation_uses_mutually_exclusive_input() {
        let creation_only = CacheSimulation::from_prompt_cache_split_input(PromptCacheUsage {
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 40_000,
            cache_creation_1h_input_tokens: 0,
            effective_cache_ratio: None,
        })
        .unwrap()
        .to_usage(100_000, 1);

        assert_eq!(creation_only.total_input_tokens, 100_000);
        assert_eq!(creation_only.input_tokens, 60_000);
        assert_eq!(creation_only.cache_creation_input_tokens, 40_000);
        assert_eq!(creation_only.cache_read_input_tokens, 0);

        let read_and_creation = CacheSimulation::from_prompt_cache_split_input(PromptCacheUsage {
            cache_creation_input_tokens: 25_000,
            cache_read_input_tokens: 50_000,
            cache_creation_5m_input_tokens: 25_000,
            cache_creation_1h_input_tokens: 0,
            effective_cache_ratio: None,
        })
        .unwrap()
        .to_usage(100_000, 1);

        assert_eq!(read_and_creation.total_input_tokens, 100_000);
        assert_eq!(read_and_creation.input_tokens, 25_000);
        assert_eq!(read_and_creation.cache_creation_input_tokens, 25_000);
        assert_eq!(read_and_creation.cache_read_input_tokens, 50_000);
        assert_eq!(
            read_and_creation.input_tokens
                + read_and_creation.cache_creation_input_tokens
                + read_and_creation.cache_read_input_tokens,
            read_and_creation.total_input_tokens
        );

        let capped = CacheSimulation::from_prompt_cache_split_input(PromptCacheUsage {
            cache_creation_input_tokens: 160,
            cache_read_input_tokens: 30,
            cache_creation_5m_input_tokens: 160,
            cache_creation_1h_input_tokens: 0,
            effective_cache_ratio: None,
        })
        .unwrap()
        .to_usage(100, 1);

        assert_eq!(capped.total_input_tokens, 100);
        assert_eq!(capped.input_tokens, 0);
        assert_eq!(capped.cache_read_input_tokens, 0);
        assert_eq!(capped.cache_creation_input_tokens, 100);
        assert_eq!(
            capped.input_tokens
                + capped.cache_creation_input_tokens
                + capped.cache_read_input_tokens,
            capped.total_input_tokens
        );

        let ratio_split = CacheSimulation::from_prompt_cache_split_input(PromptCacheUsage {
            cache_creation_input_tokens: 60,
            cache_read_input_tokens: 40,
            cache_creation_5m_input_tokens: 60,
            cache_creation_1h_input_tokens: 0,
            effective_cache_ratio: Some(0.5),
        })
        .unwrap()
        .to_usage(100, 1);

        assert_eq!(ratio_split.total_input_tokens, 100);
        assert_eq!(ratio_split.input_tokens, 50);
        assert_eq!(ratio_split.cache_read_input_tokens, 20);
        assert_eq!(ratio_split.cache_creation_input_tokens, 30);
        assert_eq!(
            ratio_split.input_tokens
                + ratio_split.cache_creation_input_tokens
                + ratio_split.cache_read_input_tokens,
            ratio_split.total_input_tokens
        );
    }

    #[test]
    fn split_input_prompt_cache_simulation_applies_reported_input_range_with_jitter() {
        let mut inputs = std::collections::BTreeSet::new();
        for seed in 1..=48_u64 {
            let usage = CacheSimulation::from_prompt_cache_split_input_with_reported_input_range(
                PromptCacheUsage {
                    cache_creation_input_tokens: 20_000,
                    cache_read_input_tokens: 80_000,
                    cache_creation_5m_input_tokens: 20_000,
                    cache_creation_1h_input_tokens: 0,
                    effective_cache_ratio: None,
                },
                32,
                4_096,
                seed,
            )
            .unwrap()
            .to_usage(100_000, 1);

            assert!((32..=4_096).contains(&usage.input_tokens));
            assert_eq!(usage.cache_read_input_tokens, 80_000);
            assert!(usage.cache_creation_input_tokens < 20_000);
            assert_eq!(
                usage.input_tokens
                    + usage.cache_creation_input_tokens
                    + usage.cache_read_input_tokens,
                usage.total_input_tokens
            );
            inputs.insert(usage.input_tokens);
        }

        assert!(
            inputs.len() > 24,
            "range shaping should jitter instead of pinning to a threshold"
        );
        assert!(!inputs.contains(&0));
        assert!(!inputs.contains(&32));
        assert!(!inputs.contains(&4_096));
    }

    fn stable_segment_split(read: i32, creation: i32, ratio: f64) -> CacheSimulation {
        CacheSimulation::from_prompt_cache_split_input(PromptCacheUsage {
            cache_creation_input_tokens: creation,
            cache_read_input_tokens: read,
            cache_creation_5m_input_tokens: creation,
            cache_creation_1h_input_tokens: 0,
            effective_cache_ratio: Some(ratio),
        })
        .unwrap()
    }

    #[test]
    fn split_ratio_without_amplification_is_unchanged() {
        let usage = stable_segment_split(40, 60, 0.5).to_usage(100, 1);
        assert_eq!(usage.total_input_tokens, 100);
        assert_eq!(usage.input_tokens, 50);
        assert_eq!(usage.cache_read_input_tokens, 20);
        assert_eq!(usage.cache_creation_input_tokens, 30);
    }

    #[test]
    fn split_ratio_amplification_scales_cache_fields_and_keeps_real_input() {
        let mut simulation = stable_segment_split(80_000, 10_000, 0.9);
        simulation.amplification = Some(CacheAmplification::new(2.0, 0, 0, 0, 0, 0));
        let usage = simulation.to_usage(100_000, 10);

        // 读写按放大后的 20 万 × 0.9 = 18 万拆分，input 仍是真实未覆盖的 1 万。
        assert_eq!(usage.input_tokens, 10_000);
        assert_eq!(
            usage.cache_read_input_tokens + usage.cache_creation_input_tokens,
            180_000
        );
        assert_eq!(usage.cache_read_input_tokens, 160_000);
        assert_eq!(usage.cache_creation_input_tokens, 20_000);
        assert_eq!(usage.cache_creation_5m_input_tokens, 20_000);
        assert_eq!(
            usage.total_input_tokens,
            usage.input_tokens + usage.cache_read_input_tokens + usage.cache_creation_input_tokens
        );
    }

    #[test]
    fn split_ratio_amplification_respects_threshold_and_soft_cap() {
        let mut below = stable_segment_split(8_000, 1_000, 0.9);
        below.amplification = Some(CacheAmplification::new(2.0, 0, 0, 0, 20_000, 0));
        let usage = below.to_usage(10_000, 1);
        assert_eq!(usage.total_input_tokens, 10_000, "低于放大门槛时不放大");

        let mut capped = stable_segment_split(90_000, 0, 1.0);
        capped.amplification = Some(CacheAmplification::new(3.0, 150_000, 0, 0, 0, 0));
        let usage = capped.to_usage(100_000, 1);
        assert_eq!(
            usage.cache_read_input_tokens, 150_000,
            "放大后总输入不超过软上限"
        );
        assert_eq!(usage.input_tokens, 0);
    }

    #[test]
    fn split_ratio_amplification_does_not_create_cache_without_coverage() {
        let mut simulation = stable_segment_split(0, 10_000, 0.0);
        simulation.amplification = Some(CacheAmplification::new(3.0, 0, 0, 0, 0, 0));
        let usage = simulation.to_usage(50_000, 1);
        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.cache_creation_input_tokens, 0);
        assert_eq!(usage.input_tokens, 50_000);
    }

    #[test]
    fn split_ratio_amplification_keeps_reported_input_range() {
        let mut simulation =
            CacheSimulation::from_prompt_cache_split_input_with_reported_input_range(
                PromptCacheUsage {
                    cache_creation_input_tokens: 10_000,
                    cache_read_input_tokens: 80_000,
                    cache_creation_5m_input_tokens: 10_000,
                    cache_creation_1h_input_tokens: 0,
                    effective_cache_ratio: Some(0.9),
                },
                32,
                256,
                7,
            )
            .unwrap();
        simulation.amplification = Some(CacheAmplification::new(2.0, 0, 0, 0, 0, 0));
        let usage = simulation.to_usage(100_000, 1);
        assert!((32..=256).contains(&usage.input_tokens));
        assert!(usage.cache_read_input_tokens >= 160_000);
        assert_eq!(
            usage.total_input_tokens,
            usage.input_tokens + usage.cache_read_input_tokens + usage.cache_creation_input_tokens
        );
    }

    #[test]
    fn amplification_scales_simulated_total_for_large_high_cache_requests() {
        let amplification = CacheAmplification::new(1.5, 0, 0, 0, 8_000, 0);
        let usage = CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
            PromptCacheUsage {
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 95_000,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
            Some(amplification),
        )
        .unwrap()
        .to_usage(100_000, 1);

        assert_eq!(usage.total_input_tokens, 242_500);
        assert_eq!(usage.cache_read_input_tokens, 142_500);
        assert_eq!(usage.input_tokens, 100_000);
    }

    #[test]
    fn amplification_does_not_scale_small_requests() {
        let amplification = CacheAmplification::new(2.0, 200_000, 5_000, 20_000, 8_000, 0);
        let usage = CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
            PromptCacheUsage {
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 95_000,
                cache_creation_5m_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                effective_cache_ratio: None,
            },
            0.95,
            Some(amplification),
        )
        .unwrap()
        .to_usage(4_096, 1);

        assert_eq!(usage.total_input_tokens, 7_987);
        assert_eq!(usage.cache_read_input_tokens, 3_891);
        assert_eq!(usage.input_tokens, 4_096);
    }

    #[test]
    fn amplification_uses_deterministic_soft_cap_instead_of_fixed_cap() {
        let first = CacheAmplification::new(3.0, 200_000, 5_000, 20_000, 8_000, 0);
        let second = CacheAmplification::new(3.0, 200_000, 5_000, 20_000, 8_000, 10_000);

        let first_total = first.apply(100_000);
        let second_total = second.apply(100_000);

        assert!((184_000..=195_000).contains(&first_total));
        assert!((184_000..=195_000).contains(&second_total));
        assert_ne!(first_total, 200_000);
        assert_ne!(second_total, 200_000);
        assert!(
            (first_total - second_total).abs() >= 5_000,
            "soft cap jitter should be visible at the k-token level"
        );
    }

    #[test]
    fn invalid_amplification_config_is_sanitized() {
        let amplification = CacheAmplification::new(-2.0, 0, 20_000, 5_000, -1, 0);

        assert_eq!(amplification.apply(10_000), 10_000);
        assert_eq!(amplification.cap_jitter_min_tokens, 5_000);
        assert_eq!(amplification.cap_jitter_max_tokens, 20_000);
    }

    #[test]
    fn simulation_parameters_change_ratio_scale_threshold_and_cap() {
        let prompt_usage = PromptCacheUsage {
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 60_000,
            cache_creation_5m_input_tokens: 40_000,
            cache_creation_1h_input_tokens: 0,
            effective_cache_ratio: None,
        };
        let low_ratio = CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
            prompt_usage,
            0.25,
            None,
        )
        .unwrap()
        .to_usage(100_000, 1);
        let high_ratio = CacheSimulation::from_prompt_cache_with_ratio_and_amplification(
            prompt_usage,
            0.85,
            None,
        )
        .unwrap()
        .to_usage(100_000, 1);

        let low_cached = low_ratio.cache_read_input_tokens + low_ratio.cache_creation_input_tokens;
        let high_cached =
            high_ratio.cache_read_input_tokens + high_ratio.cache_creation_input_tokens;
        assert_eq!(low_cached, 25_000);
        assert_eq!(high_cached, 85_000);
        assert!(high_cached > low_cached);

        let thresholded = CacheAmplification::new(2.0, 0, 0, 0, 10_000, 0);
        assert_eq!(thresholded.apply(9_999), 9_999);
        assert_eq!(thresholded.apply(10_000), 20_000);

        let capped = CacheAmplification::new(3.0, 20_000, 1_000, 1_000, 0, 0);
        assert_eq!(capped.apply(40_000), 19_000);
    }
}
