#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReportedUsageFieldMode {
    Raw,
    Preserve,
    SampleMax,
    SampleTarget,
}

impl Default for ReportedUsageFieldMode {
    fn default() -> Self {
        Self::Preserve
    }
}

/// 单个 usage 字段的下游上报策略。
///
/// 这些策略只用于把内部计算出的 usage 整理成下游响应和后台记录看到的 usage；
/// 不参与 prompt-cache tracker、reader 命中或上游请求计算。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportedUsageFieldPolicy {
    #[serde(default)]
    pub mode: ReportedUsageFieldMode,

    /// `sample-max` 的上限。
    #[serde(default)]
    pub max_tokens: i32,

    /// `sample-target` 的中心目标值。
    #[serde(default)]
    pub target_tokens: i32,

    /// `sample-target` 的常规最大倍率。writer 默认 1.1，即约 110%。
    #[serde(default = "default_reported_usage_normal_max_multiplier")]
    pub normal_max_multiplier: f64,

    /// input 被压低后的差值是否转入缓存口径。
    ///
    /// 有 cache-read 证据时转入 cache_read_input_tokens；没有 read 证据时转入
    /// cache_creation_input_tokens，避免首轮/无 read 请求把真实输入差额直接丢掉。
    #[serde(default)]
    pub move_delta_to_cache_read: bool,
}

impl Default for ReportedUsageFieldPolicy {
    fn default() -> Self {
        Self {
            mode: ReportedUsageFieldMode::Preserve,
            max_tokens: 0,
            target_tokens: 0,
            normal_max_multiplier: default_reported_usage_normal_max_multiplier(),
            move_delta_to_cache_read: false,
        }
    }
}

impl ReportedUsageFieldPolicy {
    pub fn preserve() -> Self {
        Self::default()
    }

    pub fn raw() -> Self {
        Self {
            mode: ReportedUsageFieldMode::Raw,
            ..Self::default()
        }
    }

    pub fn sample_max(max_tokens: i32) -> Self {
        Self {
            mode: ReportedUsageFieldMode::SampleMax,
            max_tokens,
            ..Self::default()
        }
    }

    pub fn sample_input_max(max_tokens: i32) -> Self {
        Self {
            move_delta_to_cache_read: true,
            ..Self::sample_max(max_tokens)
        }
    }

    pub fn sample_target(target_tokens: i32) -> Self {
        Self {
            mode: ReportedUsageFieldMode::SampleTarget,
            target_tokens,
            ..Self::default()
        }
    }

    pub fn sample_target_with_multiplier(target_tokens: i32, normal_max_multiplier: f64) -> Self {
        Self {
            normal_max_multiplier,
            ..Self::sample_target(target_tokens)
        }
    }

    pub fn normalized(&self) -> Self {
        let mut normalized = self.clone();
        normalized.max_tokens = normalized.max_tokens.max(0);
        normalized.target_tokens = normalized.target_tokens.max(0);
        normalized.normal_max_multiplier =
            normalize_reported_usage_normal_max_multiplier(normalized.normal_max_multiplier);
        normalized
    }

    pub(crate) fn validate(&self, label: &str) -> Result<(), String> {
        if self.max_tokens < 0 {
            return Err(format!("{} 的 sample-max 上限不能小于 0", label));
        }
        if self.target_tokens < 0 {
            return Err(format!("{} 的 sample-target 目标值不能小于 0", label));
        }
        if !self.normal_max_multiplier.is_finite() || self.normal_max_multiplier < 1.0 {
            return Err(format!(
                "{} 的 sample-target 最大倍率必须大于或等于 1",
                label
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportedUsagePathPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// 命中该路径的非流式请求是否全部透传上游 usage（强制关）。
    ///
    /// 该字段保留旧的 usage projection 命名以兼容现有配置。开启后，非流式请求不进入
    /// 本系统 usage 整形、input 采样和补偿，也不会读取或写入本地 prompt-cache 状态；
    /// 账号非流式响应会保持上游 usage 原样返回，本地凭证会使用上游 metadata 原始 usage。
    /// 关闭时按路径策略整形；是否额外要求官方缓存条件见 `strict_cache_eligibility_non_stream`。
    /// 流式请求不受影响。
    /// 全局策略模板里开启会影响继承该模板的路径，路径级配置可单独覆盖。
    #[serde(default)]
    pub skip_non_stream_usage_projection: bool,

    /// 流式请求是否按官方缓存条件严格检查，默认关闭。
    ///
    /// 开启后，流式请求只有带 cache_control（块级或顶层自动缓存），且断点前内容达到模型最小
    /// 缓存长度时才按路径策略整形，其余透传上游 usage、不读写本地缓存状态。关闭时不看有没有
    /// cache_control，整条请求按已标记处理，直接按路径策略整形；只有整条请求都短于模型最小
    /// 缓存长度时仍透传（官方也不会缓存这种请求）。
    #[serde(default)]
    pub strict_cache_eligibility_stream: bool,

    /// 非流式请求是否按官方缓存条件严格检查，默认关闭。规则同
    /// `strict_cache_eligibility_stream`；`skip_non_stream_usage_projection` 开启时非流式一律透传，
    /// 不再看这个开关。
    #[serde(default)]
    pub strict_cache_eligibility_non_stream: bool,

    /// 最终下游上报的 cache_read_input_tokens 上限。
    ///
    /// 该限制在 input 差值转入 cache read 之后执行，只向下裁剪，不会抬高小值。
    /// 0 表示关闭最终守护。
    #[serde(default = "default_final_cache_read_max_tokens")]
    pub final_cache_read_max_tokens: i32,

    /// 读取缓存最终上限的确定性扣减下限。
    #[serde(default)]
    pub final_cache_read_jitter_min_tokens: i32,

    /// 读取缓存最终上限的确定性扣减上限。
    #[serde(default)]
    pub final_cache_read_jitter_max_tokens: i32,

    /// 最终下游上报的 cache_creation_input_tokens 上限。
    ///
    /// 该限制在 input 差值转入 cache creation 之后执行，只向下裁剪，不会抬高小值。
    /// 0 表示关闭最终守护。
    #[serde(default = "default_final_cache_creation_max_tokens")]
    pub final_cache_creation_max_tokens: i32,

    /// 写入缓存最终上限的确定性扣减下限。
    #[serde(default = "default_reported_usage_final_cache_creation_jitter_min_tokens")]
    pub final_cache_creation_jitter_min_tokens: i32,

    /// 写入缓存最终上限的确定性扣减上限。
    #[serde(default = "default_reported_usage_final_cache_creation_jitter_max_tokens")]
    pub final_cache_creation_jitter_max_tokens: i32,

    /// 是否启用 output 字段最终限制逻辑。
    ///
    /// 关闭后，只执行 output 字段自身的 raw/preserve/sample-* 改写，不再执行放大或最终上限裁剪。
    #[serde(default = "default_true")]
    pub final_output_guard_enabled: bool,

    /// output 字段完成 raw/preserve/sample-* 改写后的放大阈值。
    ///
    /// 0 表示关闭。大于该阈值时才按 output_uplift_percent 放大。
    #[serde(default = "default_reported_usage_output_uplift_min_tokens")]
    pub output_uplift_min_tokens: i32,

    /// output 字段完成 raw/preserve/sample-* 改写后的放大百分比。
    ///
    /// 0 表示关闭，最大按 200% 归一化。
    #[serde(default = "default_reported_usage_output_uplift_percent")]
    pub output_uplift_percent: u32,

    /// output 字段最终上限。
    ///
    /// 0 表示关闭。生效时会先扣减 final_output_jitter_* 得到有效上限，再向下裁剪。
    #[serde(default = "default_reported_usage_final_output_max_tokens")]
    pub final_output_max_tokens: i32,

    /// output 最终上限的确定性扣减下限。
    #[serde(default = "default_reported_usage_final_output_jitter_min_tokens")]
    pub final_output_jitter_min_tokens: i32,

    /// output 最终上限的确定性扣减上限。
    #[serde(default = "default_reported_usage_final_output_jitter_max_tokens")]
    pub final_output_jitter_max_tokens: i32,

    #[serde(default)]
    pub input: ReportedUsageFieldPolicy,

    #[serde(default)]
    pub output: ReportedUsageFieldPolicy,

    #[serde(default)]
    pub cache_read: ReportedUsageFieldPolicy,

    #[serde(default)]
    pub cache_creation: ReportedUsageFieldPolicy,
}

impl Default for ReportedUsagePathPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            skip_non_stream_usage_projection: false,
            strict_cache_eligibility_stream: false,
            strict_cache_eligibility_non_stream: false,
            final_cache_read_max_tokens: default_final_cache_read_max_tokens(),
            final_cache_read_jitter_min_tokens: 0,
            final_cache_read_jitter_max_tokens: 0,
            final_cache_creation_max_tokens: default_final_cache_creation_max_tokens(),
            final_cache_creation_jitter_min_tokens:
                default_reported_usage_final_cache_creation_jitter_min_tokens(),
            final_cache_creation_jitter_max_tokens:
                default_reported_usage_final_cache_creation_jitter_max_tokens(),
            final_output_guard_enabled: true,
            output_uplift_min_tokens: default_reported_usage_output_uplift_min_tokens(),
            output_uplift_percent: default_reported_usage_output_uplift_percent(),
            final_output_max_tokens: default_reported_usage_final_output_max_tokens(),
            final_output_jitter_min_tokens: default_reported_usage_final_output_jitter_min_tokens(),
            final_output_jitter_max_tokens: default_reported_usage_final_output_jitter_max_tokens(),
            input: ReportedUsageFieldPolicy::raw(),
            output: ReportedUsageFieldPolicy::raw(),
            cache_read: ReportedUsageFieldPolicy::preserve(),
            cache_creation: ReportedUsageFieldPolicy::preserve(),
        }
    }
}

impl ReportedUsagePathPolicy {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    /// Whether a request of this kind must meet the official cache conditions (a cache_control
    /// breakpoint and a prefix at the model minimum) before the route strategy shapes it.
    pub fn strict_cache_eligibility(&self, stream: bool) -> bool {
        if stream {
            self.strict_cache_eligibility_stream
        } else {
            self.strict_cache_eligibility_non_stream
        }
    }

    pub fn normalized(&self) -> Self {
        let final_cache_read_max_tokens = self.final_cache_read_max_tokens.max(0);
        let mut final_cache_read_jitter_min_tokens = self
            .final_cache_read_jitter_min_tokens
            .max(0)
            .min(final_cache_read_max_tokens);
        let final_cache_read_jitter_max_tokens = self
            .final_cache_read_jitter_max_tokens
            .max(0)
            .min(final_cache_read_max_tokens);
        if final_cache_read_jitter_min_tokens > final_cache_read_jitter_max_tokens {
            final_cache_read_jitter_min_tokens = final_cache_read_jitter_max_tokens;
        }
        let final_cache_creation_max_tokens = self.final_cache_creation_max_tokens.max(0);
        let mut final_cache_creation_jitter_min_tokens = self
            .final_cache_creation_jitter_min_tokens
            .max(0)
            .min(final_cache_creation_max_tokens);
        let final_cache_creation_jitter_max_tokens = self
            .final_cache_creation_jitter_max_tokens
            .max(0)
            .min(final_cache_creation_max_tokens);
        if final_cache_creation_jitter_min_tokens > final_cache_creation_jitter_max_tokens {
            final_cache_creation_jitter_min_tokens = final_cache_creation_jitter_max_tokens;
        }
        let final_output_max_tokens = self.final_output_max_tokens.max(0);
        let mut final_output_jitter_min_tokens = self
            .final_output_jitter_min_tokens
            .max(0)
            .min(final_output_max_tokens);
        let final_output_jitter_max_tokens = self
            .final_output_jitter_max_tokens
            .max(0)
            .min(final_output_max_tokens);
        if final_output_jitter_min_tokens > final_output_jitter_max_tokens {
            final_output_jitter_min_tokens = final_output_jitter_max_tokens;
        }

        Self {
            enabled: self.enabled,
            skip_non_stream_usage_projection: self.skip_non_stream_usage_projection,
            strict_cache_eligibility_stream: self.strict_cache_eligibility_stream,
            strict_cache_eligibility_non_stream: self.strict_cache_eligibility_non_stream,
            final_cache_read_max_tokens,
            final_cache_read_jitter_min_tokens,
            final_cache_read_jitter_max_tokens,
            final_cache_creation_max_tokens,
            final_cache_creation_jitter_min_tokens,
            final_cache_creation_jitter_max_tokens,
            final_output_guard_enabled: self.final_output_guard_enabled,
            output_uplift_min_tokens: self.output_uplift_min_tokens.max(0),
            output_uplift_percent: self.output_uplift_percent.min(200),
            final_output_max_tokens,
            final_output_jitter_min_tokens,
            final_output_jitter_max_tokens,
            input: self.input.normalized(),
            output: self.output.normalized(),
            cache_read: self.cache_read.normalized(),
            cache_creation: self.cache_creation.normalized(),
        }
    }

    pub(crate) fn validate(&self, label: &str) -> Result<(), String> {
        self.input.validate(&format!("{} input", label))?;
        self.output.validate(&format!("{} output", label))?;
        self.cache_read.validate(&format!("{} cacheRead", label))?;
        self.cache_creation
            .validate(&format!("{} cacheCreation", label))?;
        if self.final_cache_read_max_tokens < 0 {
            return Err(format!("{} finalCacheReadMaxTokens 不能小于 0", label));
        }
        if self.final_cache_read_jitter_min_tokens < 0
            || self.final_cache_read_jitter_max_tokens < 0
        {
            return Err(format!(
                "{} finalCacheReadJitterMinTokens 和 finalCacheReadJitterMaxTokens 不能小于 0",
                label
            ));
        }
        if self.final_cache_read_jitter_min_tokens > self.final_cache_read_jitter_max_tokens {
            return Err(format!(
                "{} finalCacheReadJitterMinTokens 不能大于 finalCacheReadJitterMaxTokens",
                label
            ));
        }
        if self.final_cache_read_max_tokens > 0
            && self.final_cache_read_jitter_max_tokens > self.final_cache_read_max_tokens
        {
            return Err(format!(
                "{} finalCacheReadJitterMaxTokens 不能大于 finalCacheReadMaxTokens",
                label
            ));
        }
        if self.final_cache_creation_max_tokens < 0 {
            return Err(format!("{} finalCacheCreationMaxTokens 不能小于 0", label));
        }
        if self.final_cache_creation_jitter_min_tokens < 0
            || self.final_cache_creation_jitter_max_tokens < 0
        {
            return Err(format!(
                "{} finalCacheCreationJitterMinTokens 和 finalCacheCreationJitterMaxTokens 不能小于 0",
                label
            ));
        }
        if self.final_cache_creation_jitter_min_tokens > self.final_cache_creation_jitter_max_tokens
        {
            return Err(format!(
                "{} finalCacheCreationJitterMinTokens 不能大于 finalCacheCreationJitterMaxTokens",
                label
            ));
        }
        if self.final_cache_creation_max_tokens > 0
            && self.final_cache_creation_jitter_max_tokens > self.final_cache_creation_max_tokens
        {
            return Err(format!(
                "{} finalCacheCreationJitterMaxTokens 不能大于 finalCacheCreationMaxTokens",
                label
            ));
        }
        if self.output_uplift_min_tokens < 0 {
            return Err(format!("{} outputUpliftMinTokens 不能小于 0", label));
        }
        if self.final_output_max_tokens < 0 {
            return Err(format!("{} finalOutputMaxTokens 不能小于 0", label));
        }
        if self.final_output_jitter_min_tokens < 0 || self.final_output_jitter_max_tokens < 0 {
            return Err(format!(
                "{} finalOutputJitterMinTokens 和 finalOutputJitterMaxTokens 不能小于 0",
                label
            ));
        }
        if self.final_output_jitter_min_tokens > self.final_output_jitter_max_tokens {
            return Err(format!(
                "{} finalOutputJitterMinTokens 不能大于 finalOutputJitterMaxTokens",
                label
            ));
        }
        if self.final_output_max_tokens > 0
            && self.final_output_jitter_max_tokens > self.final_output_max_tokens
        {
            return Err(format!(
                "{} finalOutputJitterMaxTokens 不能大于 finalOutputMaxTokens",
                label
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportedUsageConfig {
    #[serde(default)]
    pub default: ReportedUsagePathPolicy,
}

impl Default for ReportedUsageConfig {
    fn default() -> Self {
        Self {
            default: ReportedUsagePathPolicy::default(),
        }
    }
}
impl ReportedUsageConfig {
    pub fn normalized(&self) -> Self {
        Self {
            default: self.default.normalized(),
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        self.default.validate("默认上报策略")
    }
    pub fn policy_for_path(&self, _path: &str) -> ReportedUsagePathPolicy {
        self.default.normalized()
    }
}

/// 本地 prompt-cache creation 上报频次控制的状态维度。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromptCacheCreationControlScopeMode {
    /// 同一凭据、会话、模型独立控制，最贴近真实账号缓存隔离。
    CredentialConversationModel,
    /// 同一会话、模型共享控制，默认值；跨凭据调度时也会降低重复 creation 上报频次。
    ConversationModel,
}

impl Default for PromptCacheCreationControlScopeMode {
    fn default() -> Self {
        Self::ConversationModel
    }
}

/// 本地 prompt-cache creation 上报频次控制。
///
/// 该配置不改变 `PromptCacheTracker` 的缓存命中/创建计算，只在最终 usage
/// 上报前限制 `cache_creation_input_tokens` 出现频次。被抑制的 creation
/// 默认回到 `input_tokens`，避免只因为隐藏 creation 就降低总输入口径。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PromptCacheCreationControlConfig {
    /// 总开关。默认开启，用来抑制连续会话里过于频繁的本地模拟 cache creation 上报。
    #[serde(default)]
    pub enabled: bool,

    /// 状态维度。默认按会话/模型跨凭据共享，也可按凭据/会话/模型隔离。
    #[serde(default)]
    pub scope_mode: PromptCacheCreationControlScopeMode,

    /// 同一控制维度下，两次 creation 之间至少间隔多少次成功请求。
    #[serde(default = "default_prompt_cache_creation_min_successes_between")]
    pub min_successful_requests_between_creation: u32,

    /// 同一控制维度下，两次 creation 之间至少间隔多少秒。0 表示不限制。
    #[serde(default = "default_prompt_cache_creation_min_interval_secs")]
    pub min_creation_interval_secs: u64,

    /// 被抑制的 creation 累计到多少 tokens 后才允许下一次 creation。0 表示不限制。
    #[serde(default = "default_prompt_cache_creation_min_delta_tokens")]
    pub min_creation_delta_tokens: i32,

    /// 单次最多允许上报多少 creation tokens。0 表示不限制。
    #[serde(default = "default_prompt_cache_creation_max_tokens_per_event")]
    pub max_creation_tokens_per_event: i32,

    /// creation 额度窗口长度。0 表示关闭窗口额度控制。
    #[serde(default = "default_prompt_cache_creation_budget_window_secs")]
    pub creation_budget_window_secs: u64,

    /// 单个额度窗口内最多允许上报多少 creation tokens。0 表示不限制。
    #[serde(default = "default_prompt_cache_creation_max_tokens_per_window")]
    pub max_creation_tokens_per_window: i32,

    /// 控制器状态空闲多久后过期。0 表示不按空闲时间清理。
    #[serde(default = "default_prompt_cache_creation_expire_after_idle_secs")]
    pub expire_after_idle_secs: u64,
}

impl Default for PromptCacheCreationControlConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scope_mode: PromptCacheCreationControlScopeMode::default(),
            min_successful_requests_between_creation:
                default_prompt_cache_creation_min_successes_between(),
            min_creation_interval_secs: default_prompt_cache_creation_min_interval_secs(),
            min_creation_delta_tokens: default_prompt_cache_creation_min_delta_tokens(),
            max_creation_tokens_per_event: default_prompt_cache_creation_max_tokens_per_event(),
            creation_budget_window_secs: default_prompt_cache_creation_budget_window_secs(),
            max_creation_tokens_per_window: default_prompt_cache_creation_max_tokens_per_window(),
            expire_after_idle_secs: default_prompt_cache_creation_expire_after_idle_secs(),
        }
    }
}

impl PromptCacheCreationControlConfig {
    pub fn normalized(self) -> Self {
        Self {
            enabled: self.enabled,
            scope_mode: self.scope_mode,
            min_successful_requests_between_creation: self.min_successful_requests_between_creation,
            min_creation_interval_secs: self.min_creation_interval_secs,
            min_creation_delta_tokens: self.min_creation_delta_tokens.max(0),
            max_creation_tokens_per_event: self.max_creation_tokens_per_event.max(0),
            creation_budget_window_secs: self.creation_budget_window_secs,
            max_creation_tokens_per_window: self.max_creation_tokens_per_window.max(0),
            expire_after_idle_secs: self.expire_after_idle_secs,
        }
    }

    pub fn validate(self) -> Result<(), String> {
        self.validate_with_label("promptCacheCreationControl")
    }

    pub(crate) fn validate_with_label(self, label: &str) -> Result<(), String> {
        if self.min_creation_delta_tokens < 0 {
            return Err(format!("{label}.minCreationDeltaTokens 不能小于 0"));
        }
        if self.max_creation_tokens_per_event < 0 {
            return Err(format!("{label}.maxCreationTokensPerEvent 不能小于 0"));
        }
        if self.max_creation_tokens_per_window < 0 {
            return Err(format!("{label}.maxCreationTokensPerWindow 不能小于 0"));
        }

        let config = self.normalized();
        if config.min_successful_requests_between_creation > 10_000 {
            return Err(format!(
                "{label}.minSuccessfulRequestsBetweenCreation 不能大于 10000"
            ));
        }
        if config.min_creation_interval_secs > 7 * 24 * 60 * 60 {
            return Err(format!("{label}.minCreationIntervalSecs 不能大于 604800"));
        }
        if config.creation_budget_window_secs > 7 * 24 * 60 * 60 {
            return Err(format!("{label}.creationBudgetWindowSecs 不能大于 604800"));
        }
        if config.expire_after_idle_secs > 30 * 24 * 60 * 60 {
            return Err(format!("{label}.expireAfterIdleSecs 不能大于 2592000"));
        }
        Ok(())
    }
}
