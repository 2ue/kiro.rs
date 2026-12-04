use super::{CacheUsage, RawUsage};
use crate::config::{ReportedUsageFieldMode, ReportedUsageFieldPolicy, ReportedUsagePathPolicy};

impl CacheUsage {
    #[cfg(test)]
    pub fn with_reported_cache_creation_policy(self, policy: ReportedCacheCreationPolicy) -> Self {
        let Some((
            reported_creation,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
        )) = self.reported_cache_creation_fields(policy)
        else {
            return self;
        };

        Self {
            cache_creation_input_tokens: reported_creation,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
            input_tokens: self
                .total_input_tokens
                .saturating_sub(reported_creation)
                .saturating_sub(self.cache_read_input_tokens)
                .max(0),
            ..self
        }
    }

    #[cfg(test)]
    pub fn with_reported_cache_usage_policy(self, policy: ReportedCacheUsagePolicy) -> Self {
        self.with_reported_cache_usage_policy_and_raw(policy, self.raw_projection())
    }

    pub fn with_reported_cache_usage_policy_and_raw(
        self,
        policy: ReportedCacheUsagePolicy,
        raw: RawUsage,
    ) -> Self {
        self.with_reported_cache_usage_policy_and_raw_evidence(policy, raw, false)
    }

    pub(crate) fn with_reported_cache_usage_policy_and_raw_evidence(
        self,
        policy: ReportedCacheUsagePolicy,
        raw: RawUsage,
        cache_read_evidence: bool,
    ) -> Self {
        let raw = raw.normalized();
        if !policy.reports_local_prompt_cache() {
            return Self::from_raw_usage(raw);
        }

        let had_cache_read = cache_read_evidence
            || self.cache_read_input_tokens.max(0) > 0
            || raw.cache_read_input_tokens.max(0) > 0;
        let mut usage = self;

        usage.input_tokens = policy.input_base_value(self.input_tokens, raw.input_tokens);
        usage.output_tokens = policy.field_base_value(
            policy.policy.output.normalized(),
            self.output_tokens,
            raw.output_tokens,
        );
        usage.cache_read_input_tokens = policy.field_base_value(
            policy.policy.cache_read.normalized(),
            self.cache_read_input_tokens,
            raw.cache_read_input_tokens,
        );
        if matches!(
            policy.policy.cache_creation.normalized().mode,
            ReportedUsageFieldMode::Raw
        ) {
            usage.cache_creation_input_tokens = raw.cache_creation_input_tokens;
            usage.cache_creation_5m_input_tokens = raw.cache_creation_5m_input_tokens;
            usage.cache_creation_1h_input_tokens = raw.cache_creation_1h_input_tokens;
        }

        if let Some(output_tokens) = policy.sample_output(usage, usage.output_tokens.max(0)) {
            usage.output_tokens = output_tokens;
        }
        usage.output_tokens = policy.apply_output_post_processing(usage, usage.output_tokens);
        if let Some(cache_read_input_tokens) =
            policy.sample_cache_read(usage, usage.cache_read_input_tokens.max(0))
        {
            usage.cache_read_input_tokens = cache_read_input_tokens;
        }
        if let Some(reported_creation) = policy.sample_cache_creation(usage) {
            let (cache_creation_5m_input_tokens, cache_creation_1h_input_tokens) =
                cap_cache_creation_breakdown(
                    usage.cache_creation_5m_input_tokens,
                    usage.cache_creation_1h_input_tokens,
                    reported_creation,
                );
            usage.cache_creation_input_tokens = reported_creation;
            usage.cache_creation_5m_input_tokens = cache_creation_5m_input_tokens;
            usage.cache_creation_1h_input_tokens = cache_creation_1h_input_tokens;
        }
        let current_input = usage.input_tokens.max(0);
        if current_input > 0 {
            if let Some(reported_input) = policy.sample_input(usage, current_input) {
                let input_delta = current_input.saturating_sub(reported_input);
                usage.input_tokens = reported_input;
                if input_delta > 0 && policy.input_moves_delta_to_cache_read() {
                    add_input_delta_to_reported_cache(&mut usage, input_delta, had_cache_read);
                }
            }
        }

        usage = policy.apply_final_standard_cache_guards(usage);
        usage.total_input_tokens = usage.reported_total_input_tokens();
        usage
    }

    #[cfg(test)]
    fn reported_cache_creation_fields(
        self,
        policy: ReportedCacheCreationPolicy,
    ) -> Option<(i32, i32, i32)> {
        let raw_creation = self.cache_creation_input_tokens.max(0);
        if raw_creation <= 0 {
            return None;
        }

        let cache_read_input_tokens = self.cache_read_input_tokens.max(0);
        let available_creation = self
            .total_input_tokens
            .max(0)
            .saturating_sub(cache_read_input_tokens);
        let effective_max = raw_creation
            .min(policy.normal_max_tokens())
            .min(available_creation);
        if effective_max <= 0 {
            return None;
        }

        let reported_creation = policy.sample(self, effective_max, cache_read_input_tokens > 0);
        let (cache_creation_5m_input_tokens, cache_creation_1h_input_tokens) =
            cap_cache_creation_breakdown(
                self.cache_creation_5m_input_tokens,
                self.cache_creation_1h_input_tokens,
                reported_creation,
            );

        Some((
            reported_creation,
            cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReportedCacheCreationPolicy {
    target_tokens: i32,
    normal_max_multiplier: f64,
    seed: u64,
}

impl ReportedCacheCreationPolicy {
    #[cfg(test)]
    fn new(target_tokens: i32, seed: u64) -> Option<Self> {
        let target_tokens = target_tokens.max(0);
        (target_tokens > 0).then_some(Self {
            target_tokens,
            normal_max_multiplier: 1.1,
            seed,
        })
    }

    fn normal_max_tokens(self) -> i32 {
        ((self.target_tokens as f64) * self.normal_max_multiplier)
            .round()
            .clamp(1.0, i32::MAX as f64) as i32
    }

    fn sample(self, usage: CacheUsage, effective_max: i32, has_cache_read: bool) -> i32 {
        if effective_max <= 0 {
            return 0;
        }

        let random = self.random_for_usage(usage);
        let bucket_roll = (random % 100) as i32;
        let value_roll = splitmix64(random ^ 0x9e37_79b9_7f4a_7c15);
        if has_cache_read && bucket_roll < 20 {
            return 0;
        }

        let normal_max = self.normal_max_tokens().max(1);
        let buckets: &[(i32, i32, i32)] = if has_cache_read {
            &[(45, 1, 10), (75, 11, 45), (93, 46, 85), (100, 86, 100)]
        } else {
            &[(35, 1, 12), (70, 13, 50), (92, 51, 88), (100, 89, 100)]
        };

        let (_, low_pct, high_pct) = buckets
            .iter()
            .find(|(threshold, _, _)| bucket_roll < *threshold)
            .copied()
            .unwrap_or_else(|| *buckets.last().expect("reported cache buckets"));
        let low = percent_of(normal_max, low_pct).max(1);
        let high = percent_of(normal_max, high_pct).max(low);
        sample_in_range(value_roll, low, high, effective_max)
    }

    fn random_for_usage(self, usage: CacheUsage) -> u64 {
        let mut state = self.seed ^ 0xd6e8_feb8_6659_fd93;
        for value in [
            self.target_tokens,
            usage.total_input_tokens,
            usage.input_tokens,
            usage.cache_creation_input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_5m_input_tokens,
            usage.cache_creation_1h_input_tokens,
        ] {
            state = splitmix64(state ^ value.max(0) as u64);
        }
        state
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReportedCacheUsagePolicy {
    policy: ReportedUsagePathPolicy,
    seed: u64,
}

impl ReportedCacheUsagePolicy {
    pub fn from_path_policy(policy: ReportedUsagePathPolicy, seed: u64) -> Option<Self> {
        Some(Self {
            policy: policy.normalized(),
            seed,
        })
    }

    pub(crate) fn with_usage_capabilities(
        mut self,
        capabilities: super::UsageCapabilities,
    ) -> Self {
        if !capabilities.has_cache_creation {
            self.policy.cache_creation = ReportedUsageFieldPolicy::preserve();
            self.policy.final_cache_creation_max_tokens = 0;
            self.policy.final_cache_creation_jitter_min_tokens = 0;
            self.policy.final_cache_creation_jitter_max_tokens = 0;
        }
        self
    }

    pub(crate) fn with_cache_read_evidence(
        mut self,
        capabilities: super::UsageCapabilities,
        has_read: bool,
    ) -> Self {
        if !capabilities.has_cache_creation
            && !has_read
            && self.policy.input.move_delta_to_cache_read
        {
            self.policy.input = ReportedUsageFieldPolicy::preserve();
        }
        self
    }

    pub fn should_rewrite_local_prompt_cache_usage(&self, usage: CacheUsage) -> bool {
        if !self.reports_local_prompt_cache() {
            return false;
        }

        let input = self.policy.input.normalized();
        let rewrites_input = matches!(input.mode, ReportedUsageFieldMode::SampleMax)
            && input.max_tokens > 0
            && usage.input_tokens > input.max_tokens;
        rewrites_input
            || self.should_rewrite_output(usage)
            || self.should_cap_final_cache_creation(usage)
            || self.should_cap_final_cache_read(usage)
    }

    fn reports_local_prompt_cache(&self) -> bool {
        self.policy.enabled
    }

    #[cfg(test)]
    pub fn new(
        creation_target_tokens: i32,
        uncached_input_max_tokens: i32,
        seed: u64,
    ) -> Option<Self> {
        Self::from_path_policy(
            ReportedUsagePathPolicy {
                input: crate::config::ReportedUsageFieldPolicy::sample_input_max(
                    uncached_input_max_tokens,
                ),
                cache_creation: crate::config::ReportedUsageFieldPolicy::sample_target(
                    creation_target_tokens,
                ),
                ..ReportedUsagePathPolicy::default()
            },
            seed,
        )
    }

    #[cfg(test)]
    pub fn input_only(uncached_input_max_tokens: i32, seed: u64) -> Option<Self> {
        Self::from_path_policy(
            ReportedUsagePathPolicy {
                input: crate::config::ReportedUsageFieldPolicy::sample_input_max(
                    uncached_input_max_tokens,
                ),
                ..ReportedUsagePathPolicy::default()
            },
            seed,
        )
    }

    fn input_moves_delta_to_cache_read(&self) -> bool {
        self.policy.input.move_delta_to_cache_read
    }

    fn should_cap_final_cache_read(&self, usage: CacheUsage) -> bool {
        self.final_cache_read_effective_cap(usage)
            .map(|cap| usage.cache_read_input_tokens.max(0) > cap)
            .unwrap_or(false)
    }

    fn should_cap_final_cache_creation(&self, usage: CacheUsage) -> bool {
        self.final_cache_creation_effective_cap(usage)
            .map(|cap| usage.cache_creation_input_tokens.max(0) > cap)
            .unwrap_or(false)
    }

    fn field_base_value(
        &self,
        field: ReportedUsageFieldPolicy,
        computed_value: i32,
        raw_value: i32,
    ) -> i32 {
        match field.mode {
            ReportedUsageFieldMode::Raw => raw_value.max(0),
            ReportedUsageFieldMode::Preserve
            | ReportedUsageFieldMode::SampleMax
            | ReportedUsageFieldMode::SampleTarget => computed_value.max(0),
        }
    }

    fn input_base_value(&self, computed_value: i32, raw_value: i32) -> i32 {
        match self.policy.input.normalized().mode {
            ReportedUsageFieldMode::Raw
            | ReportedUsageFieldMode::SampleMax
            | ReportedUsageFieldMode::SampleTarget => raw_value.max(0),
            ReportedUsageFieldMode::Preserve => computed_value.max(0),
        }
    }

    fn sample_cache_creation(&self, usage: CacheUsage) -> Option<i32> {
        let raw_creation = usage.cache_creation_input_tokens.max(0);
        if raw_creation <= 0 {
            return None;
        }
        let field = self.policy.cache_creation.normalized();
        let policy = match field.mode {
            ReportedUsageFieldMode::Raw | ReportedUsageFieldMode::Preserve => return None,
            ReportedUsageFieldMode::SampleMax => ReportedCacheCreationPolicy {
                target_tokens: field.max_tokens,
                normal_max_multiplier: 1.0,
                seed: self.seed,
            },
            ReportedUsageFieldMode::SampleTarget => ReportedCacheCreationPolicy {
                target_tokens: field.target_tokens,
                normal_max_multiplier: field.normal_max_multiplier,
                seed: self.seed,
            },
        };
        if policy.target_tokens <= 0 {
            return None;
        }
        let cache_read_input_tokens = usage.cache_read_input_tokens.max(0);
        let effective_max = raw_creation.min(policy.normal_max_tokens());
        (effective_max > 0)
            .then(|| policy.sample(usage, effective_max, cache_read_input_tokens > 0))
    }

    fn sample_input(&self, usage: CacheUsage, current_input: i32) -> Option<i32> {
        self.sample_field(
            self.policy.input.normalized(),
            usage,
            current_input,
            0xa24b_aed4_963e_e407,
        )
        .map(|value| value.min(current_input).max(1))
    }

    fn sample_output(&self, usage: CacheUsage, current_output: i32) -> Option<i32> {
        self.sample_field(
            self.policy.output.normalized(),
            usage,
            current_output,
            0x6d2b_79f5_aa54_21d1,
        )
    }

    fn should_rewrite_output(&self, usage: CacheUsage) -> bool {
        let output = self.policy.output.normalized();
        let output_tokens = usage.output_tokens.max(0);
        if output_tokens <= 0 {
            return false;
        }
        let rewrites_output_field = match output.mode {
            ReportedUsageFieldMode::SampleMax => output.max_tokens > 0,
            ReportedUsageFieldMode::SampleTarget => output.target_tokens > 0,
            ReportedUsageFieldMode::Raw | ReportedUsageFieldMode::Preserve => false,
        };

        rewrites_output_field
            || self.output_uplift_would_apply(output_tokens)
            || self
                .final_output_effective_cap(usage)
                .is_some_and(|cap| output_tokens > cap)
    }

    fn apply_output_post_processing(&self, usage: CacheUsage, output_tokens: i32) -> i32 {
        if !self.final_output_guard_enabled() {
            return output_tokens.max(0);
        }
        let output_tokens = self.apply_output_uplift(output_tokens);
        self.apply_final_output_guard(usage, output_tokens)
    }

    fn final_output_guard_enabled(&self) -> bool {
        self.policy.final_output_guard_enabled
    }

    fn output_uplift_would_apply(&self, output_tokens: i32) -> bool {
        if !self.final_output_guard_enabled() {
            return false;
        }
        let min_tokens = self.policy.output_uplift_min_tokens.max(0);
        let percent = self.policy.output_uplift_percent.min(200);
        percent > 0 && min_tokens > 0 && output_tokens > min_tokens
    }

    fn apply_output_uplift(&self, output_tokens: i32) -> i32 {
        let output_tokens = output_tokens.max(0);
        if !self.output_uplift_would_apply(output_tokens) {
            return output_tokens;
        }
        uplift_tokens_by_percent(output_tokens, self.policy.output_uplift_percent)
    }

    fn apply_final_output_guard(&self, usage: CacheUsage, output_tokens: i32) -> i32 {
        let output_tokens = output_tokens.max(0);
        let Some(cap) = self.final_output_effective_cap(usage) else {
            return output_tokens;
        };
        output_tokens.min(cap)
    }

    fn sample_cache_read(&self, usage: CacheUsage, current_read: i32) -> Option<i32> {
        self.sample_field(
            self.policy.cache_read.normalized(),
            usage,
            current_read,
            0x94d0_49bb_1331_11eb,
        )
    }

    pub fn apply_final_cache_read_guard(&self, usage: CacheUsage) -> CacheUsage {
        if !self.reports_local_prompt_cache() {
            return usage;
        }
        self.apply_final_cache_read_guard_for_standard_fields(usage)
    }

    fn apply_final_cache_read_guard_for_standard_fields(
        &self,
        mut usage: CacheUsage,
    ) -> CacheUsage {
        let Some(cap) = self.final_cache_read_effective_cap(usage) else {
            return usage;
        };
        usage.cache_read_input_tokens = usage.cache_read_input_tokens.max(0).min(cap);
        usage.total_input_tokens = usage.reported_total_input_tokens();
        usage
    }

    pub fn apply_final_cache_creation_guard(&self, usage: CacheUsage) -> CacheUsage {
        if !self.reports_local_prompt_cache() {
            return usage;
        }
        self.apply_final_cache_creation_guard_for_standard_fields(usage)
    }

    fn apply_final_cache_creation_guard_for_standard_fields(
        &self,
        mut usage: CacheUsage,
    ) -> CacheUsage {
        let Some(cap) = self.final_cache_creation_effective_cap(usage) else {
            return usage;
        };
        usage.cache_creation_input_tokens = usage.cache_creation_input_tokens.max(0).min(cap);
        let (cache_creation_5m_input_tokens, cache_creation_1h_input_tokens) =
            cap_cache_creation_breakdown(
                usage.cache_creation_5m_input_tokens,
                usage.cache_creation_1h_input_tokens,
                usage.cache_creation_input_tokens,
            );
        usage.cache_creation_5m_input_tokens = cache_creation_5m_input_tokens;
        usage.cache_creation_1h_input_tokens = cache_creation_1h_input_tokens;
        usage.total_input_tokens = usage.reported_total_input_tokens();
        usage
    }

    pub fn apply_final_standard_cache_guards(&self, usage: CacheUsage) -> CacheUsage {
        let usage = self.apply_final_cache_read_guard(usage);
        self.apply_final_cache_creation_guard(usage)
    }

    /// Apply only the final downstream-standard cache field caps.
    ///
    /// This intentionally ignores `reportedUsage.enabled`: routes such as `prefix_tool` can opt
    /// out of full reported-usage projection while still keeping public standard fields bounded.
    /// Raw and diagnostic usage snapshots are preserved by their callers.
    pub fn apply_final_standard_cache_guards_for_standard_fields(
        &self,
        usage: CacheUsage,
    ) -> CacheUsage {
        let usage = self.apply_final_cache_read_guard_for_standard_fields(usage);
        self.apply_final_cache_creation_guard_for_standard_fields(usage)
    }

    pub fn apply_final_output_guard_to_usage(&self, mut usage: CacheUsage) -> CacheUsage {
        if !self.reports_local_prompt_cache() {
            return usage;
        }
        if !self.final_output_guard_enabled() {
            return usage;
        }
        usage.output_tokens = self.apply_final_output_guard(usage, usage.output_tokens);
        usage
    }

    pub fn apply_final_input_guard(&self, mut usage: CacheUsage) -> CacheUsage {
        if !self.reports_local_prompt_cache() {
            return usage;
        }

        let had_cache_read = usage.cache_read_input_tokens.max(0) > 0;
        let current_input = usage.input_tokens.max(0);
        if current_input <= 0 {
            return usage;
        }
        if !self.should_cap_final_input(current_input) {
            return usage;
        }
        let Some(reported_input) = self.sample_input(usage, current_input) else {
            return usage;
        };
        let input_delta = current_input.saturating_sub(reported_input);
        usage.input_tokens = reported_input;
        if input_delta > 0 && self.input_moves_delta_to_cache_read() {
            add_input_delta_to_reported_cache(&mut usage, input_delta, had_cache_read);
        }
        usage.total_input_tokens = usage.reported_total_input_tokens();
        usage
    }

    fn should_cap_final_input(&self, current_input: i32) -> bool {
        if current_input <= 0 {
            return false;
        }
        let field = self.policy.input.normalized();
        match field.mode {
            ReportedUsageFieldMode::SampleMax => {
                let max_tokens = field.max_tokens.max(0);
                max_tokens > 0 && current_input > max_tokens
            }
            ReportedUsageFieldMode::SampleTarget => {
                let policy = ReportedCacheCreationPolicy {
                    target_tokens: field.target_tokens.max(0),
                    normal_max_multiplier: field.normal_max_multiplier,
                    seed: self.seed,
                };
                let max_tokens = policy.normal_max_tokens();
                max_tokens > 0 && current_input > max_tokens
            }
            ReportedUsageFieldMode::Raw | ReportedUsageFieldMode::Preserve => false,
        }
    }

    /// 下游 input 的允许上限（sample-max / sample-target 的上限，0 表示不限）。
    pub fn reported_input_max_tokens(&self) -> i32 {
        if !self.reports_local_prompt_cache() {
            return 0;
        }
        let field = self.policy.input.normalized();
        match field.mode {
            ReportedUsageFieldMode::SampleMax => field.max_tokens.max(0),
            ReportedUsageFieldMode::SampleTarget => ReportedCacheCreationPolicy {
                target_tokens: field.target_tokens.max(0),
                normal_max_multiplier: field.normal_max_multiplier,
                seed: self.seed,
            }
            .normal_max_tokens(),
            ReportedUsageFieldMode::Raw | ReportedUsageFieldMode::Preserve => 0,
        }
    }

    /// 下游 cache_read / cache_creation 的最终有效上限（0 表示不限）。
    pub fn final_cache_caps(&self, usage: CacheUsage) -> (i32, i32) {
        if !self.reports_local_prompt_cache() {
            return (0, 0);
        }
        (
            self.final_cache_read_effective_cap(usage).unwrap_or(0),
            self.final_cache_creation_effective_cap(usage).unwrap_or(0),
        )
    }

    fn final_cache_read_effective_cap(&self, usage: CacheUsage) -> Option<i32> {
        let max_tokens = self.policy.final_cache_read_max_tokens.max(0);
        if max_tokens <= 0 {
            return None;
        }

        let jitter_min = self
            .policy
            .final_cache_read_jitter_min_tokens
            .max(0)
            .min(max_tokens);
        let jitter_max = self
            .policy
            .final_cache_read_jitter_max_tokens
            .max(0)
            .min(max_tokens);
        let (jitter_min, jitter_max) = if jitter_min <= jitter_max {
            (jitter_min, jitter_max)
        } else {
            (jitter_max, jitter_min)
        };

        let jitter = if jitter_max > 0 {
            sample_zero_based_range(
                splitmix64(self.random_for_usage(usage) ^ 0x4d52_8db9_f7a6_2b3c),
                jitter_min,
                jitter_max,
            )
        } else {
            0
        };
        Some(max_tokens.saturating_sub(jitter))
    }

    fn final_cache_creation_effective_cap(&self, usage: CacheUsage) -> Option<i32> {
        let max_tokens = self.policy.final_cache_creation_max_tokens.max(0);
        if max_tokens <= 0 {
            return None;
        }

        let jitter_min = self
            .policy
            .final_cache_creation_jitter_min_tokens
            .max(0)
            .min(max_tokens);
        let jitter_max = self
            .policy
            .final_cache_creation_jitter_max_tokens
            .max(0)
            .min(max_tokens);
        let (jitter_min, jitter_max) = if jitter_min <= jitter_max {
            (jitter_min, jitter_max)
        } else {
            (jitter_max, jitter_min)
        };

        let jitter = if jitter_max > 0 {
            sample_zero_based_range(
                splitmix64(self.random_for_usage(usage) ^ 0x17e2_9f4b_8c05_c631),
                jitter_min,
                jitter_max,
            )
        } else {
            0
        };
        Some(max_tokens.saturating_sub(jitter))
    }

    fn final_output_effective_cap(&self, usage: CacheUsage) -> Option<i32> {
        if !self.final_output_guard_enabled() {
            return None;
        }
        let max_tokens = self.policy.final_output_max_tokens.max(0);
        if max_tokens <= 0 {
            return None;
        }

        let jitter_min = self
            .policy
            .final_output_jitter_min_tokens
            .max(0)
            .min(max_tokens);
        let jitter_max = self
            .policy
            .final_output_jitter_max_tokens
            .max(0)
            .min(max_tokens);
        let (jitter_min, jitter_max) = if jitter_min <= jitter_max {
            (jitter_min, jitter_max)
        } else {
            (jitter_max, jitter_min)
        };

        let jitter = if jitter_max > 0 {
            sample_zero_based_range(
                splitmix64(self.random_for_usage(usage) ^ 0xb31a_1269_53f0_9d41),
                jitter_min,
                jitter_max,
            )
        } else {
            0
        };
        Some(max_tokens.saturating_sub(jitter))
    }

    fn sample_field(
        &self,
        field: ReportedUsageFieldPolicy,
        usage: CacheUsage,
        current_value: i32,
        salt: u64,
    ) -> Option<i32> {
        if current_value <= 0 {
            return None;
        }
        let max_tokens = match field.mode {
            ReportedUsageFieldMode::Raw | ReportedUsageFieldMode::Preserve => return None,
            ReportedUsageFieldMode::SampleMax => field.max_tokens.max(0).min(current_value),
            ReportedUsageFieldMode::SampleTarget => {
                let policy = ReportedCacheCreationPolicy {
                    target_tokens: field.target_tokens.max(0),
                    normal_max_multiplier: field.normal_max_multiplier,
                    seed: self.seed,
                };
                policy.normal_max_tokens().min(current_value)
            }
        };
        if max_tokens <= 0 {
            return None;
        }

        let random = self.random_for_usage(usage);
        let bucket_roll = (random % 100) as i32;
        let value_roll = splitmix64(random ^ salt);

        let buckets: &[(i32, i32, i32)] = &[(70, 2, 25), (95, 26, 70), (100, 71, 100)];
        let (_, low_pct, high_pct) = buckets
            .iter()
            .find(|(threshold, _, _)| bucket_roll < *threshold)
            .copied()
            .unwrap_or_else(|| *buckets.last().expect("reported input buckets"));
        let low = percent_of(max_tokens, low_pct).max(1);
        let high = percent_of(max_tokens, high_pct).max(low);

        Some(sample_in_range(value_roll, low, high, max_tokens))
    }

    fn random_for_usage(&self, usage: CacheUsage) -> u64 {
        let mut state = self.seed ^ 0x69b2_3f0a_9c7d_f1e5;
        for value in [
            self.policy.input.max_tokens,
            self.policy.input.target_tokens,
            self.policy.output.max_tokens,
            self.policy.output.target_tokens,
            self.policy.cache_read.max_tokens,
            self.policy.cache_read.target_tokens,
            self.policy.cache_creation.max_tokens,
            self.policy.cache_creation.target_tokens,
            self.policy.final_cache_read_max_tokens,
            self.policy.final_cache_read_jitter_min_tokens,
            self.policy.final_cache_read_jitter_max_tokens,
            self.policy.final_cache_creation_max_tokens,
            self.policy.final_cache_creation_jitter_min_tokens,
            self.policy.final_cache_creation_jitter_max_tokens,
            usage.total_input_tokens,
            usage.input_tokens,
            usage.cache_creation_input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_5m_input_tokens,
            usage.cache_creation_1h_input_tokens,
        ] {
            state = splitmix64(state ^ value.max(0) as u64);
        }
        state
    }
}

fn percent_of(value: i32, percent: i32) -> i32 {
    ((value as i64) * (percent as i64) / 100).min(i32::MAX as i64) as i32
}

fn sample_in_range(random: u64, low: i32, high: i32, effective_max: i32) -> i32 {
    let effective_max = effective_max.max(1);
    let mut low = low.clamp(1, effective_max);
    let mut high = high.clamp(1, effective_max);
    if low > high {
        low = 1;
        high = effective_max;
    }

    let span = (high - low + 1) as u64;
    low + (random % span) as i32
}

fn sample_zero_based_range(random: u64, low: i32, high: i32) -> i32 {
    let low = low.max(0);
    let high = high.max(low);
    let span = (i64::from(high) - i64::from(low) + 1) as u64;
    low + (random % span) as i32
}

/// output 超过 `min_tokens` 时按 `percent`（上限 200）放大；`min_tokens` 为 0 时所有非零 output 都放大。
pub fn uplift_output_tokens(tokens: i32, min_tokens: i32, percent: u32) -> i32 {
    let tokens = tokens.max(0);
    if percent == 0 || tokens <= min_tokens.max(0) {
        return tokens;
    }
    uplift_tokens_by_percent(tokens, percent)
}

fn uplift_tokens_by_percent(tokens: i32, percent: u32) -> i32 {
    let tokens = tokens.max(0);
    let percent = percent.min(200);
    if tokens <= 0 || percent == 0 {
        return tokens;
    }
    let numerator = tokens as i64 * (100 + percent) as i64;
    ((numerator + 99) / 100).clamp(0, i32::MAX as i64) as i32
}

fn add_input_delta_to_reported_cache(
    usage: &mut CacheUsage,
    input_delta: i32,
    had_cache_read: bool,
) {
    let input_delta = input_delta.max(0);
    if input_delta <= 0 {
        return;
    }

    if had_cache_read {
        usage.cache_read_input_tokens = usage
            .cache_read_input_tokens
            .max(0)
            .saturating_add(input_delta);
        return;
    }

    add_cache_creation_delta(usage, input_delta);
}

fn add_cache_creation_delta(usage: &mut CacheUsage, delta: i32) {
    let delta = delta.max(0);
    if delta <= 0 {
        return;
    }

    let existing_creation = usage.cache_creation_input_tokens.max(0);
    let (cache_creation_5m_input_tokens, cache_creation_1h_input_tokens) =
        cap_cache_creation_breakdown(
            usage.cache_creation_5m_input_tokens,
            usage.cache_creation_1h_input_tokens,
            existing_creation,
        );
    usage.cache_creation_input_tokens = existing_creation.saturating_add(delta);
    usage.cache_creation_5m_input_tokens = cache_creation_5m_input_tokens.saturating_add(delta);
    usage.cache_creation_1h_input_tokens = cache_creation_1h_input_tokens;
}

pub(super) fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

pub(super) fn cap_cache_creation_breakdown(cache5m: i32, cache1h: i32, limit: i32) -> (i32, i32) {
    let limit = limit.max(0);
    let cache5m = cache5m.max(0);
    let cache1h = cache1h.max(0);
    let total = cache5m.saturating_add(cache1h);
    if limit <= 0 || total <= 0 {
        return (0, 0);
    }
    if total <= limit {
        return (cache5m, cache1h);
    }

    let capped_5m = ((cache5m as i64) * (limit as i64) / (total as i64)) as i32;
    let capped_1h = limit.saturating_sub(capped_5m);
    (capped_5m, capped_1h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ReportedUsageFieldPolicy, ReportedUsagePathPolicy};

    #[test]
    fn uplift_output_tokens_applies_threshold_and_cap() {
        assert_eq!(uplift_output_tokens(500, 600, 200), 500);
        assert_eq!(uplift_output_tokens(600, 600, 200), 600);
        assert_eq!(uplift_output_tokens(1_000, 600, 200), 3_000);
        assert_eq!(uplift_output_tokens(1_000, 0, 50), 1_500);
        assert_eq!(uplift_output_tokens(1_000, 0, 0), 1_000);
        assert_eq!(uplift_output_tokens(0, 0, 100), 0);
        assert_eq!(
            uplift_output_tokens(1_000, 0, 500),
            3_000,
            "放大比例上限 200%"
        );
    }

    #[test]
    fn reported_creation_policy_rewrites_only_writer_and_preserves_read() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 5_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 75_000,
            cache_creation_5m_input_tokens: 30_000,
            cache_creation_1h_input_tokens: 10_000,
        };
        let policy = ReportedCacheCreationPolicy::new(3_000, 13).unwrap();

        let reported = usage.with_reported_cache_creation_policy(policy);

        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
        assert_eq!(reported.output_tokens, 9);
        assert_eq!(reported.cache_read_input_tokens, 75_000);
        assert!((0..=3_300).contains(&reported.cache_creation_input_tokens));
        assert_eq!(
            reported.cache_creation_input_tokens,
            reported
                .cache_creation_5m_input_tokens
                .saturating_add(reported.cache_creation_1h_input_tokens)
        );
        assert_eq!(
            reported.input_tokens,
            reported
                .total_input_tokens
                .saturating_sub(reported.cache_read_input_tokens)
                .saturating_sub(reported.cache_creation_input_tokens)
        );
    }

    #[test]
    fn reported_creation_policy_can_report_zero_writer_when_read_exists() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 5_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 75_000,
            cache_creation_5m_input_tokens: 40_000,
            cache_creation_1h_input_tokens: 0,
        };

        let found_zero = (0..500).any(|seed| {
            usage
                .with_reported_cache_creation_policy(
                    ReportedCacheCreationPolicy::new(3_000, seed).unwrap(),
                )
                .cache_creation_input_tokens
                == 0
        });

        assert!(found_zero);
    }

    #[test]
    fn reported_creation_policy_keeps_writer_nonzero_without_read() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 80_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 30_000,
            cache_creation_1h_input_tokens: 10_000,
        };

        for seed in 0..200 {
            let reported = usage.with_reported_cache_creation_policy(
                ReportedCacheCreationPolicy::new(3_000, seed).unwrap(),
            );
            assert!(
                (1..=3_300).contains(&reported.cache_creation_input_tokens),
                "seed {seed} produced {}",
                reported.cache_creation_input_tokens
            );
        }
    }

    #[test]
    fn reported_creation_policy_samples_natural_non_monotonic_values() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 80_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 40_000,
            cache_creation_1h_input_tokens: 0,
        };
        let values: Vec<i32> = (0..24)
            .map(|seed| {
                usage
                    .with_reported_cache_creation_policy(
                        ReportedCacheCreationPolicy::new(3_000, seed).unwrap(),
                    )
                    .cache_creation_input_tokens
            })
            .collect();

        assert!(values.iter().all(|value| (1..=3_300).contains(value)));
        assert!(values.windows(2).any(|pair| pair[1] < pair[0]));
        assert!(values.iter().any(|value| value % 10 != 0));
    }

    #[test]
    fn reported_usage_policy_moves_uncached_input_into_read_cache() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 5_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 75_000,
            cache_creation_5m_input_tokens: 30_000,
            cache_creation_1h_input_tokens: 10_000,
        };
        let policy = ReportedCacheUsagePolicy::new(3_000, 96, 13).unwrap();

        let reported = usage.with_reported_cache_usage_policy(policy);

        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
        assert_eq!(reported.output_tokens, 9);
        assert!((0..=3_300).contains(&reported.cache_creation_input_tokens));
        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(
            reported.cache_read_input_tokens,
            usage
                .cache_read_input_tokens
                .saturating_add(usage.input_tokens.saturating_sub(reported.input_tokens))
        );
        assert!(reported.cache_read_input_tokens < 80_000);
    }

    #[test]
    fn reported_usage_policy_samples_input_from_raw_request_value() {
        let usage = CacheUsage {
            total_input_tokens: 195_000,
            input_tokens: 100_000,
            output_tokens: 9,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 95_000,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(12_345, 9);
        let policy = ReportedCacheUsagePolicy::input_only(96, 29).unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(
            reported.cache_read_input_tokens,
            usage
                .cache_read_input_tokens
                .saturating_add(raw.input_tokens.saturating_sub(reported.input_tokens))
        );
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_samples_input_without_existing_read() {
        let usage = CacheUsage {
            total_input_tokens: 150_000,
            input_tokens: 100_000,
            output_tokens: 9,
            cache_creation_input_tokens: 50_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 50_000,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(100_000, 9);
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                ..ReportedUsagePathPolicy::default()
            },
            29,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(reported.cache_read_input_tokens, 0);
        assert_eq!(
            reported.cache_creation_input_tokens,
            50_000 + raw.input_tokens.saturating_sub(reported.input_tokens)
        );
        assert_eq!(
            reported.cache_creation_5m_input_tokens,
            50_000 + raw.input_tokens.saturating_sub(reported.input_tokens)
        );
        assert_eq!(reported.cache_creation_1h_input_tokens, 0);
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_uses_read_evidence_without_importing_read_value() {
        let usage = CacheUsage {
            total_input_tokens: 100_000,
            input_tokens: 100_000,
            output_tokens: 9,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(100_000, 9);
        let policy = ReportedCacheUsagePolicy::input_only(96, 29).unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw_evidence(policy, raw, true);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(
            reported.cache_read_input_tokens,
            raw.input_tokens.saturating_sub(reported.input_tokens)
        );
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn final_input_guard_samples_input_without_existing_read() {
        let usage = CacheUsage {
            total_input_tokens: 1_234,
            input_tokens: 1_234,
            output_tokens: 9,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                ..ReportedUsagePathPolicy::default()
            },
            29,
        )
        .unwrap();

        let reported = policy.apply_final_input_guard(usage);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(reported.cache_read_input_tokens, 0);
        assert_eq!(
            reported.cache_creation_input_tokens,
            usage.input_tokens.saturating_sub(reported.input_tokens)
        );
        assert_eq!(
            reported.cache_creation_5m_input_tokens,
            usage.input_tokens.saturating_sub(reported.input_tokens)
        );
        assert_eq!(reported.cache_creation_1h_input_tokens, 0);
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_raw_fields_keep_request_input_and_output() {
        let usage = CacheUsage {
            total_input_tokens: 242_500,
            input_tokens: 100_000,
            output_tokens: 777,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 142_500,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(100_000, 12);
        let policy =
            ReportedCacheUsagePolicy::from_path_policy(ReportedUsagePathPolicy::default(), 0)
                .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert_eq!(reported.input_tokens, 100_000);
        assert_eq!(reported.output_tokens, 12);
        assert_eq!(reported.cache_read_input_tokens, 142_500);
        assert_eq!(reported.cache_creation_input_tokens, 0);
        assert_eq!(reported.total_input_tokens, 242_500);
    }

    #[test]
    fn reported_usage_policy_caps_final_cache_read_after_input_delta() {
        let usage = CacheUsage {
            total_input_tokens: 940_913,
            input_tokens: 662_673,
            output_tokens: 45,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 278_240,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(662_673, 45);
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_read_max_tokens: 300_000,
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                ..ReportedUsagePathPolicy::default()
            },
            71,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(reported.cache_read_input_tokens, 300_000);
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_caps_final_cache_creation_after_input_delta() {
        let usage = CacheUsage {
            total_input_tokens: 1_050_000,
            input_tokens: 1_020_000,
            output_tokens: 45,
            cache_creation_input_tokens: 30_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 30_000,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(1_020_000, 45);
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_creation_max_tokens: 400_000,
                final_cache_creation_jitter_min_tokens: 0,
                final_cache_creation_jitter_max_tokens: 0,
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                ..ReportedUsagePathPolicy::default()
            },
            71,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(reported.cache_read_input_tokens, 0);
        assert_eq!(reported.cache_creation_input_tokens, 400_000);
        assert_eq!(reported.cache_creation_5m_input_tokens, 400_000);
        assert_eq!(reported.cache_creation_1h_input_tokens, 0);
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_applies_deterministic_final_cache_creation_jitter() {
        let usage = CacheUsage {
            total_input_tokens: 1_050_000,
            input_tokens: 1_020_000,
            output_tokens: 45,
            cache_creation_input_tokens: 30_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 20_000,
            cache_creation_1h_input_tokens: 10_000,
        };
        let raw = RawUsage::uncached(1_020_000, 45);
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_creation_max_tokens: 400_000,
                final_cache_creation_jitter_min_tokens: 20_000,
                final_cache_creation_jitter_max_tokens: 45_000,
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                ..ReportedUsagePathPolicy::default()
            },
            71,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy.clone(), raw);
        let again = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert!((355_000..=380_000).contains(&reported.cache_creation_input_tokens));
        assert_eq!(
            reported.cache_creation_input_tokens,
            again.cache_creation_input_tokens
        );
        assert_eq!(
            reported.cache_creation_5m_input_tokens + reported.cache_creation_1h_input_tokens,
            reported.cache_creation_input_tokens
        );
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_final_cache_creation_guard_does_not_inflate_small_values() {
        let usage = CacheUsage {
            total_input_tokens: 250_050,
            input_tokens: 50,
            output_tokens: 9,
            cache_creation_input_tokens: 250_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 150_000,
            cache_creation_1h_input_tokens: 100_000,
        };
        let raw = RawUsage::uncached(50, 9);
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_creation_max_tokens: 400_000,
                final_cache_creation_jitter_min_tokens: 20_000,
                final_cache_creation_jitter_max_tokens: 45_000,
                ..ReportedUsagePathPolicy::default()
            },
            71,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert_eq!(reported.cache_creation_input_tokens, 250_000);
        assert_eq!(reported.cache_creation_5m_input_tokens, 150_000);
        assert_eq!(reported.cache_creation_1h_input_tokens, 100_000);
        assert_eq!(reported.total_input_tokens, 250_050);
    }

    #[test]
    fn standard_cache_field_guard_caps_without_full_reported_usage_projection() {
        let usage = CacheUsage {
            total_input_tokens: 5_200_349,
            input_tokens: 349,
            output_tokens: 17,
            cache_creation_input_tokens: 2_500_000,
            cache_read_input_tokens: 2_700_000,
            cache_creation_5m_input_tokens: 1_600_000,
            cache_creation_1h_input_tokens: 900_000,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                enabled: false,
                final_cache_read_max_tokens: 700_000,
                final_cache_creation_max_tokens: 400_000,
                final_cache_creation_jitter_min_tokens: 0,
                final_cache_creation_jitter_max_tokens: 0,
                ..ReportedUsagePathPolicy::default()
            },
            7,
        )
        .unwrap();

        assert_eq!(policy.apply_final_standard_cache_guards(usage), usage);
        let guarded = policy.apply_final_standard_cache_guards_for_standard_fields(usage);

        assert_eq!(guarded.input_tokens, 349);
        assert_eq!(guarded.output_tokens, 17);
        assert_eq!(guarded.cache_read_input_tokens, 700_000);
        assert_eq!(guarded.cache_creation_input_tokens, 400_000);
        assert_eq!(guarded.cache_creation_5m_input_tokens, 256_000);
        assert_eq!(guarded.cache_creation_1h_input_tokens, 144_000);
        assert_eq!(
            guarded.total_input_tokens,
            guarded.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_path_policy_shapes_input_output_read_and_creation_fields() {
        let usage = CacheUsage {
            total_input_tokens: 760_000,
            input_tokens: 420_000,
            output_tokens: 12_000,
            cache_creation_input_tokens: 80_000,
            cache_read_input_tokens: 260_000,
            cache_creation_5m_input_tokens: 60_000,
            cache_creation_1h_input_tokens: 20_000,
        };
        let raw = RawUsage {
            input_tokens: 300_000,
            output_tokens: 8_000,
            cache_creation_input_tokens: 1_000,
            cache_read_input_tokens: 2_000,
            cache_creation_5m_input_tokens: 1_000,
            cache_creation_1h_input_tokens: 0,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_read_max_tokens: 180_000,
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                output: ReportedUsageFieldPolicy::sample_target_with_multiplier(900, 1.2),
                cache_read: ReportedUsageFieldPolicy::sample_max(150_000),
                cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(6_000, 1.4),
                ..ReportedUsagePathPolicy::default()
            },
            131,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert!((1..=96).contains(&reported.input_tokens));
        assert!((1..=1_080).contains(&reported.output_tokens));
        assert_eq!(reported.cache_read_input_tokens, 180_000);
        assert!((1..=8_400).contains(&reported.cache_creation_input_tokens));
        assert!(
            reported.cache_creation_5m_input_tokens + reported.cache_creation_1h_input_tokens
                <= reported.cache_creation_input_tokens
        );
        assert_ne!(reported.output_tokens, raw.output_tokens);
        assert_ne!(
            reported.cache_read_input_tokens,
            usage.cache_read_input_tokens
        );
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_applies_output_uplift_after_output_sampling() {
        let usage = CacheUsage {
            total_input_tokens: 50_000,
            input_tokens: 50_000,
            output_tokens: 4_000,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let base_policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                output: ReportedUsageFieldPolicy::sample_max(5_000),
                ..ReportedUsagePathPolicy::default()
            },
            131,
        )
        .unwrap();
        let uplift_policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                output: ReportedUsageFieldPolicy::sample_max(5_000),
                output_uplift_min_tokens: 1,
                output_uplift_percent: 50,
                ..ReportedUsagePathPolicy::default()
            },
            131,
        )
        .unwrap();

        let base = usage.with_reported_cache_usage_policy(base_policy);
        let uplifted = usage.with_reported_cache_usage_policy(uplift_policy);

        assert!(base.output_tokens > 1);
        assert_eq!(
            uplifted.output_tokens,
            uplift_tokens_by_percent(base.output_tokens, 50)
        );
    }

    #[test]
    fn reported_usage_policy_output_uplift_uses_strict_threshold() {
        let usage = CacheUsage {
            total_input_tokens: 50_000,
            input_tokens: 50_000,
            output_tokens: 1_000,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                output_uplift_min_tokens: 1_000,
                output_uplift_percent: 50,
                ..ReportedUsagePathPolicy::default()
            },
            7,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy(policy);

        assert_eq!(reported.output_tokens, 1_000);
    }

    #[test]
    fn reported_usage_policy_caps_output_after_uplift_with_jitter() {
        let usage = CacheUsage {
            total_input_tokens: 50_000,
            input_tokens: 50_000,
            output_tokens: 10_000,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                output_uplift_min_tokens: 1_000,
                output_uplift_percent: 50,
                final_output_max_tokens: 12_000,
                final_output_jitter_min_tokens: 500,
                final_output_jitter_max_tokens: 500,
                ..ReportedUsagePathPolicy::default()
            },
            7,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy(policy);

        assert_eq!(reported.output_tokens, 11_500);
    }

    #[test]
    fn reported_usage_policy_final_output_guard_can_be_disabled() {
        let usage = CacheUsage {
            total_input_tokens: 50_000,
            input_tokens: 50_000,
            output_tokens: 10_000,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_output_guard_enabled: false,
                output_uplift_min_tokens: 1_000,
                output_uplift_percent: 50,
                final_output_max_tokens: 12_000,
                final_output_jitter_min_tokens: 500,
                final_output_jitter_max_tokens: 500,
                ..ReportedUsagePathPolicy::default()
            },
            7,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy(policy);

        assert_eq!(reported.output_tokens, 10_000);
    }

    #[test]
    fn reported_usage_parameter_sweep_does_not_create_first_turn_cache_read() {
        let mut first_turn_read_violations = 0;
        let mut later_turn_delta_merges = 0;
        let mut sampled_creation_values = Vec::new();
        let input_caps = [64, 96, 500];
        let creation_targets = [3_000, 12_000, 30_000];

        for (scenario_idx, input_cap) in input_caps.iter().copied().enumerate() {
            for (target_idx, creation_target) in creation_targets.iter().copied().enumerate() {
                for group in 0..24 {
                    for turn in 0..15 {
                        let request_input = 80_000 + group * 1_337 + turn * 97;
                        let output_tokens = 8 + (turn % 5);
                        let usage = if turn == 0 {
                            CacheUsage {
                                total_input_tokens: request_input + 50_000,
                                input_tokens: request_input,
                                output_tokens,
                                cache_creation_input_tokens: 50_000,
                                cache_read_input_tokens: 0,
                                cache_creation_5m_input_tokens: 50_000,
                                cache_creation_1h_input_tokens: 0,
                            }
                        } else {
                            let read = 45_000 + turn * 1_000;
                            let creation = if turn % 4 == 0 { 12_000 } else { 0 };
                            CacheUsage {
                                total_input_tokens: request_input + read + creation,
                                input_tokens: request_input,
                                output_tokens,
                                cache_creation_input_tokens: creation,
                                cache_read_input_tokens: read,
                                cache_creation_5m_input_tokens: creation,
                                cache_creation_1h_input_tokens: 0,
                            }
                        };
                        let policy = ReportedCacheUsagePolicy::from_path_policy(
                            ReportedUsagePathPolicy {
                                final_cache_read_max_tokens: 700_000,
                                input: ReportedUsageFieldPolicy::sample_input_max(input_cap),
                                output: ReportedUsageFieldPolicy::sample_max(2_000),
                                cache_read: ReportedUsageFieldPolicy::preserve(),
                                cache_creation:
                                    ReportedUsageFieldPolicy::sample_target_with_multiplier(
                                        creation_target,
                                        1.2,
                                    ),
                                ..ReportedUsagePathPolicy::default()
                            },
                            scenario_idx as u64 * 10_000
                                + target_idx as u64 * 1_000
                                + group as u64 * 31
                                + turn as u64,
                        )
                        .unwrap();
                        let reported = usage.with_reported_cache_usage_policy_and_raw(
                            policy,
                            RawUsage::uncached(request_input, output_tokens),
                        );

                        assert!((1..=input_cap).contains(&reported.input_tokens));
                        assert_eq!(
                            reported.total_input_tokens,
                            reported.reported_total_input_tokens()
                        );
                        if turn == 0 {
                            if reported.cache_read_input_tokens > 0 {
                                first_turn_read_violations += 1;
                            }
                            assert_eq!(reported.cache_read_input_tokens, 0);
                        } else {
                            assert!(
                                reported.cache_read_input_tokens >= usage.cache_read_input_tokens
                            );
                            if reported.cache_read_input_tokens > usage.cache_read_input_tokens {
                                later_turn_delta_merges += 1;
                            }
                        }
                        if turn == 0 {
                            assert!(
                                reported.cache_creation_input_tokens
                                    >= request_input.saturating_sub(reported.input_tokens)
                            );
                        } else if reported.cache_creation_input_tokens > 0 {
                            sampled_creation_values.push(reported.cache_creation_input_tokens);
                            assert!(
                                reported.cache_creation_input_tokens
                                    <= ((creation_target as f64) * 1.2).round() as i32
                            );
                        }
                    }
                }
            }
        }

        let unique_creation_values = sampled_creation_values
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len();
        println!(
            "CACHE_SWEEP reported_usage groups=216 turns_per_group=15 first_turn_read_violations={first_turn_read_violations} later_turn_delta_merges={later_turn_delta_merges} unique_creation_values={unique_creation_values}"
        );
        assert_eq!(first_turn_read_violations, 0);
        assert!(later_turn_delta_merges > 0);
        assert!(unique_creation_values > 60);
    }

    #[test]
    fn reported_usage_policy_applies_deterministic_final_cache_read_jitter() {
        let usage = CacheUsage {
            total_input_tokens: 940_913,
            input_tokens: 662_673,
            output_tokens: 45,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 278_240,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(662_673, 45);
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_read_max_tokens: 300_000,
                final_cache_read_jitter_min_tokens: 8_000,
                final_cache_read_jitter_max_tokens: 24_000,
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                ..ReportedUsagePathPolicy::default()
            },
            71,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy.clone(), raw);
        let again = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert!((276_000..=292_000).contains(&reported.cache_read_input_tokens));
        assert_eq!(
            reported.cache_read_input_tokens,
            again.cache_read_input_tokens
        );
        assert_eq!(reported.input_tokens, again.input_tokens);
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_final_cache_read_guard_does_not_inflate_small_values() {
        let usage = CacheUsage {
            total_input_tokens: 200_050,
            input_tokens: 50,
            output_tokens: 9,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 200_000,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(50, 9);
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_read_max_tokens: 300_000,
                final_cache_read_jitter_min_tokens: 8_000,
                final_cache_read_jitter_max_tokens: 24_000,
                ..ReportedUsagePathPolicy::default()
            },
            71,
        )
        .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert_eq!(reported.cache_read_input_tokens, 200_000);
        assert_eq!(reported.total_input_tokens, 200_050);
    }

    #[test]
    fn reported_usage_policy_rewrites_records_when_only_final_cache_read_guard_applies() {
        let usage = CacheUsage {
            total_input_tokens: 1_250_010,
            input_tokens: 10,
            output_tokens: 9,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 1_250_000,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_read_max_tokens: 1_000_000,
                ..ReportedUsagePathPolicy::default()
            },
            0,
        )
        .unwrap();

        assert!(policy.should_rewrite_local_prompt_cache_usage(usage));
    }

    #[test]
    fn reported_usage_policy_rewrites_records_when_only_final_cache_creation_guard_applies() {
        let usage = CacheUsage {
            total_input_tokens: 1_250_010,
            input_tokens: 10,
            output_tokens: 9,
            cache_creation_input_tokens: 1_250_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 900_000,
            cache_creation_1h_input_tokens: 350_000,
        };
        let policy = ReportedCacheUsagePolicy::from_path_policy(
            ReportedUsagePathPolicy {
                final_cache_creation_max_tokens: 1_000_000,
                final_cache_creation_jitter_min_tokens: 0,
                final_cache_creation_jitter_max_tokens: 0,
                ..ReportedUsagePathPolicy::default()
            },
            0,
        )
        .unwrap();

        assert!(policy.should_rewrite_local_prompt_cache_usage(usage));
    }

    #[test]
    fn disabled_reported_usage_policy_strips_local_cache_projection() {
        let usage = CacheUsage {
            total_input_tokens: 195_000,
            input_tokens: 100_000,
            output_tokens: 9,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 95_000,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let raw = RawUsage::uncached(100_000, 9);
        let policy =
            ReportedCacheUsagePolicy::from_path_policy(ReportedUsagePathPolicy::disabled(), 0)
                .unwrap();

        let reported = usage.with_reported_cache_usage_policy_and_raw(policy, raw);

        assert_eq!(reported.total_input_tokens, 100_000);
        assert_eq!(reported.input_tokens, 100_000);
        assert_eq!(reported.cache_read_input_tokens, 0);
        assert_eq!(reported.cache_creation_input_tokens, 0);
    }

    #[test]
    fn reported_usage_policy_samples_creation_only_uncached_input() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 80_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 30_000,
            cache_creation_1h_input_tokens: 10_000,
        };
        let policy = ReportedCacheUsagePolicy::new(3_000, 96, 29).unwrap();

        let reported = usage.with_reported_cache_usage_policy(policy);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(reported.cache_read_input_tokens, 0);
        let input_delta = usage.input_tokens.saturating_sub(reported.input_tokens);
        assert!(
            (input_delta.saturating_add(1)..=input_delta.saturating_add(3_300))
                .contains(&reported.cache_creation_input_tokens)
        );
        assert_eq!(
            reported.cache_creation_input_tokens,
            reported
                .cache_creation_5m_input_tokens
                .saturating_add(reported.cache_creation_1h_input_tokens)
        );
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn input_only_reported_usage_policy_samples_input_without_cache_read() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 80_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 30_000,
            cache_creation_1h_input_tokens: 10_000,
        };
        let policy = ReportedCacheUsagePolicy::input_only(96, 29).unwrap();

        let reported = usage.with_reported_cache_usage_policy(policy);

        let input_delta = usage.input_tokens.saturating_sub(reported.input_tokens);
        assert_eq!(reported.cache_creation_input_tokens, 40_000 + input_delta);
        assert_eq!(
            reported.cache_creation_5m_input_tokens,
            30_000 + input_delta
        );
        assert_eq!(reported.cache_creation_1h_input_tokens, 10_000);
        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(reported.cache_read_input_tokens, 0);
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_samples_uncached_usage_without_cache_read() {
        let usage = CacheUsage {
            total_input_tokens: 120_000,
            input_tokens: 120_000,
            output_tokens: 9,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        let policy = ReportedCacheUsagePolicy::new(3_000, 96, 29).unwrap();

        let reported = usage.with_reported_cache_usage_policy(policy);

        assert!((1..=96).contains(&reported.input_tokens));
        assert_eq!(reported.cache_read_input_tokens, 0);
        assert_eq!(
            reported.cache_creation_input_tokens,
            usage.input_tokens.saturating_sub(reported.input_tokens)
        );
        assert_eq!(
            reported.cache_creation_5m_input_tokens,
            usage.input_tokens.saturating_sub(reported.input_tokens)
        );
        assert_eq!(reported.cache_creation_1h_input_tokens, 0);
        assert_eq!(reported.output_tokens, usage.output_tokens);
        assert_eq!(
            reported.total_input_tokens,
            reported.reported_total_input_tokens()
        );
    }

    #[test]
    fn reported_usage_policy_samples_uncached_input_naturally() {
        let usage = CacheUsage {
            total_input_tokens: 130_000,
            input_tokens: 80_000,
            output_tokens: 9,
            cache_creation_input_tokens: 40_000,
            cache_read_input_tokens: 10_000,
            cache_creation_5m_input_tokens: 40_000,
            cache_creation_1h_input_tokens: 0,
        };
        let values: Vec<i32> = (0..32)
            .map(|seed| {
                usage
                    .with_reported_cache_usage_policy(
                        ReportedCacheUsagePolicy::new(3_000, 96, seed).unwrap(),
                    )
                    .input_tokens
            })
            .collect();

        assert!(values.iter().all(|value| (1..=96).contains(value)));
        assert!(values.windows(2).any(|pair| pair[1] < pair[0]));
        assert!(values.iter().any(|value| value % 10 != 0));
        assert!(values.iter().any(|value| *value > 25));
    }
}
