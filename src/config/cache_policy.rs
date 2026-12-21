#[allow(unused_imports)]
use super::*;
use crate::common::contracts::platform::Platform;

/// 路径级 prompt-cache usage 模式。
///
/// 该枚举仍作为内部请求链路标记使用。入口路径只负责定位配置；
/// 缓存模式由 `cachePolicy` 的默认值和路径覆盖项决定。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PromptCacheSimulationMode {
    Disabled,
    HighCache,
}

impl Default for PromptCacheSimulationMode {
    fn default() -> Self {
        Self::HighCache
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CacheSimulationPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_prompt_cache_target_read_ratio")]
    pub target_read_ratio: f64,
    #[serde(default = "default_prompt_cache_token_scale")]
    pub token_scale: f64,
    #[serde(default = "default_prompt_cache_max_simulated_input_tokens")]
    pub max_simulated_input_tokens: i32,
    #[serde(default = "default_prompt_cache_cap_jitter_min_tokens")]
    pub cap_jitter_min_tokens: i32,
    #[serde(default = "default_prompt_cache_cap_jitter_max_tokens")]
    pub cap_jitter_max_tokens: i32,
    #[serde(default = "default_prompt_cache_scale_min_input_tokens")]
    pub scale_min_input_tokens: i32,
}

impl Default for CacheSimulationPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            target_read_ratio: default_prompt_cache_target_read_ratio(),
            token_scale: default_prompt_cache_token_scale(),
            max_simulated_input_tokens: default_prompt_cache_max_simulated_input_tokens(),
            cap_jitter_min_tokens: default_prompt_cache_cap_jitter_min_tokens(),
            cap_jitter_max_tokens: default_prompt_cache_cap_jitter_max_tokens(),
            scale_min_input_tokens: default_prompt_cache_scale_min_input_tokens(),
        }
    }
}

impl CacheSimulationPolicy {
    pub fn normalized(self) -> Self {
        Self {
            enabled: self.enabled,
            target_read_ratio: if self.target_read_ratio.is_finite() {
                self.target_read_ratio.clamp(0.0, 0.99)
            } else {
                default_prompt_cache_target_read_ratio()
            },
            token_scale: if self.token_scale.is_finite() {
                self.token_scale.clamp(1.0, 3.0)
            } else {
                default_prompt_cache_token_scale()
            },
            max_simulated_input_tokens: self.max_simulated_input_tokens.max(0),
            cap_jitter_min_tokens: self.cap_jitter_min_tokens.max(0),
            cap_jitter_max_tokens: self.cap_jitter_max_tokens.max(0),
            scale_min_input_tokens: self.scale_min_input_tokens.max(0),
        }
    }

    pub fn validate(self, label: &str) -> Result<(), String> {
        if !(0.0..=0.99).contains(&self.target_read_ratio) || !self.target_read_ratio.is_finite() {
            return Err(format!("{label}.targetReadRatio 必须在 0 到 0.99 之间"));
        }
        if !(1.0..=3.0).contains(&self.token_scale) || !self.token_scale.is_finite() {
            return Err(format!("{label}.tokenScale 必须在 1 到 3 之间"));
        }
        if self.max_simulated_input_tokens < 0 {
            return Err(format!("{label}.maxSimulatedInputTokens 不能小于 0"));
        }
        if self.cap_jitter_min_tokens < 0 || self.cap_jitter_max_tokens < 0 {
            return Err(format!(
                "{label}.capJitterMinTokens 和 capJitterMaxTokens 不能小于 0"
            ));
        }
        if self.cap_jitter_min_tokens > self.cap_jitter_max_tokens {
            return Err(format!(
                "{label}.capJitterMinTokens 不能大于 capJitterMaxTokens"
            ));
        }
        if self.scale_min_input_tokens < 0 {
            return Err(format!("{label}.scaleMinInputTokens 不能小于 0"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CacheSimulationPolicyPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub target_read_ratio: Option<f64>,
    #[serde(default)]
    pub token_scale: Option<f64>,
    #[serde(default)]
    pub max_simulated_input_tokens: Option<i32>,
    #[serde(default)]
    pub cap_jitter_min_tokens: Option<i32>,
    #[serde(default)]
    pub cap_jitter_max_tokens: Option<i32>,
    #[serde(default)]
    pub scale_min_input_tokens: Option<i32>,
}

impl CacheSimulationPolicyPatch {
    pub(crate) fn apply_to(self, mut policy: CacheSimulationPolicy) -> CacheSimulationPolicy {
        if let Some(value) = self.enabled {
            policy.enabled = value;
        }
        if let Some(value) = self.target_read_ratio {
            policy.target_read_ratio = value;
        }
        if let Some(value) = self.token_scale {
            policy.token_scale = value;
        }
        if let Some(value) = self.max_simulated_input_tokens {
            policy.max_simulated_input_tokens = value;
        }
        if let Some(value) = self.cap_jitter_min_tokens {
            policy.cap_jitter_min_tokens = value;
        }
        if let Some(value) = self.cap_jitter_max_tokens {
            policy.cap_jitter_max_tokens = value;
        }
        if let Some(value) = self.scale_min_input_tokens {
            policy.scale_min_input_tokens = value;
        }
        policy.normalized()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.target_read_ratio.is_none()
            && self.token_scale.is_none()
            && self.max_simulated_input_tokens.is_none()
            && self.cap_jitter_min_tokens.is_none()
            && self.cap_jitter_max_tokens.is_none()
            && self.scale_min_input_tokens.is_none()
    }

    pub(crate) fn validate_raw(&self, label: &str) -> Result<(), String> {
        if let Some(value) = self.target_read_ratio {
            if !(0.0..=0.99).contains(&value) || !value.is_finite() {
                return Err(format!("{label}.targetReadRatio 必须在 0 到 0.99 之间"));
            }
        }
        if let Some(value) = self.token_scale {
            if !(1.0..=3.0).contains(&value) || !value.is_finite() {
                return Err(format!("{label}.tokenScale 必须在 1 到 3 之间"));
            }
        }
        if self
            .max_simulated_input_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.maxSimulatedInputTokens 不能小于 0"));
        }
        if self.cap_jitter_min_tokens.is_some_and(|value| value < 0)
            || self.cap_jitter_max_tokens.is_some_and(|value| value < 0)
        {
            return Err(format!(
                "{label}.capJitterMinTokens 和 capJitterMaxTokens 不能小于 0"
            ));
        }
        if self.scale_min_input_tokens.is_some_and(|value| value < 0) {
            return Err(format!("{label}.scaleMinInputTokens 不能小于 0"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheBoundsPolicy {
    /// 每个会话 scope（conversation_id + 路由命名空间）最多保留的条目数；字段名为兼容保留。
    #[serde(default = "default_prompt_cache_max_entries_per_account")]
    pub max_entries_per_account: usize,
    #[serde(default = "default_prompt_cache_max_entries_global")]
    pub max_entries_global: usize,
    #[serde(default = "default_prompt_cache_entry_ttl_secs")]
    pub entry_ttl_secs: u64,
    #[serde(default = "default_prompt_cache_estimated_bytes_limit")]
    pub estimated_bytes_limit: u64,
}

impl Default for CacheBoundsPolicy {
    fn default() -> Self {
        Self {
            max_entries_per_account: default_prompt_cache_max_entries_per_account(),
            max_entries_global: default_prompt_cache_max_entries_global(),
            entry_ttl_secs: default_prompt_cache_entry_ttl_secs(),
            estimated_bytes_limit: default_prompt_cache_estimated_bytes_limit(),
        }
    }
}

impl CacheBoundsPolicy {
    pub fn validate(self, label: &str) -> Result<(), String> {
        if self.max_entries_global > 0 && self.max_entries_per_account > self.max_entries_global {
            return Err(format!(
                "{label}.maxEntriesPerAccount 不能大于 maxEntriesGlobal"
            ));
        }
        if self.entry_ttl_secs == 0 {
            return Err(format!("{label}.entryTtlSecs 必须大于 0"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheBoundsPolicyPatch {
    #[serde(default)]
    pub max_entries_per_account: Option<usize>,
    #[serde(default)]
    pub max_entries_global: Option<usize>,
    #[serde(default)]
    pub entry_ttl_secs: Option<u64>,
    #[serde(default)]
    pub estimated_bytes_limit: Option<u64>,
}

impl CacheBoundsPolicyPatch {
    pub(crate) fn apply_to(self, mut policy: CacheBoundsPolicy) -> CacheBoundsPolicy {
        if let Some(value) = self.max_entries_per_account {
            policy.max_entries_per_account = value;
        }
        if let Some(value) = self.max_entries_global {
            policy.max_entries_global = value;
        }
        if let Some(value) = self.entry_ttl_secs {
            policy.entry_ttl_secs = value;
        }
        if let Some(value) = self.estimated_bytes_limit {
            policy.estimated_bytes_limit = value;
        }
        policy
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.max_entries_per_account.is_none()
            && self.max_entries_global.is_none()
            && self.entry_ttl_secs.is_none()
            && self.estimated_bytes_limit.is_none()
    }

    pub(crate) fn validate_raw(&self, label: &str) -> Result<(), String> {
        if self.entry_ttl_secs == Some(0) {
            return Err(format!("{label}.entryTtlSecs 必须大于 0"));
        }
        Ok(())
    }
}

/// 下游缓存命中率与小值整形。
///
/// 默认关闭，开启后在所有缓存策略（`no_cache` 除外）的最终下游 usage 上执行：
///
/// - 按目标命中率分配读取（口径与 sub2api 一致：`read / (input + read + creation)`）；
/// - 计费不低于原始计费 × `min_cost_ratio`；
/// - 是否写入由 creation control 决定，写入大小受 `min_creation_ratio` 约束；
/// - 非零但过小的缓存读写抬到最小值。
///
/// 优先级：写入频次控制 > 不亏损 > 读写上限 > 命中率。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CacheHitShapingPolicy {
    /// 总开关，默认关闭。关闭时下游 usage 与 creation control 保持原有逻辑。
    #[serde(default)]
    pub enabled: bool,

    /// 目标命中率下限，范围 0~0.99。会话首请求（没有可读前缀）不受此约束。
    #[serde(default = "default_cache_hit_target_ratio")]
    pub target_hit_ratio: f64,

    /// 在目标值之上的确定性抖动幅度，避免每次都精确等于目标值。范围 0~0.2。
    #[serde(default = "default_cache_hit_ratio_jitter")]
    pub ratio_jitter: f64,

    /// 非零缓存读取的最小值；低于该值时抬到该值。0 表示不处理。
    #[serde(default = "default_cache_hit_min_tokens")]
    pub min_cache_read_tokens: i32,

    /// 非零缓存写入的最小值；低于该值时抬到该值（本次不允许写入时并回 input）。0 表示不处理。
    #[serde(default = "default_cache_hit_min_tokens")]
    pub min_cache_creation_tokens: i32,

    /// 下游计费下限：整形后的计费不低于原始计费的这个倍数，范围 0~5，0 表示不限制。
    #[serde(default = "default_cache_hit_min_cost_ratio")]
    pub min_cost_ratio: f64,

    /// 缓存读取上限：不超过原始输入的这个倍数，范围 0~50，0 表示不限制。
    /// 触及上限后命中率可以低于目标，计费下限仍然生效。
    #[serde(default)]
    pub max_read_multiplier: f64,

    /// 最小写入：放行写入时，写入不低于原始输入的这个比例，范围 0~5，0 表示不限制。
    #[serde(default)]
    pub min_creation_ratio: f64,

    /// 计费下限计入读取，默认关闭。开启后，计费达不到下限时按目标命中率同时增加读取和
    /// 非读取部分，读取的费用也算进下限，同样的命中率下上报的上下文更小。关闭时非读取部分
    /// 先单独满足下限，再在总量之外追加读取到目标命中率（原有行为）。
    /// 只作用于本地链路的命中率整形；上下限优先策略不使用这个开关。
    #[serde(default)]
    pub read_aware_cost_floor: bool,

    /// 计费差额补入 input，默认开启（原有行为）。计费下限仍按原来的方式在读写之间分配；
    /// 写入（和读取）补完仍低于下限时，开启则把剩余差额记入 input，关闭则舍弃剩余差额，
    /// 计费可以低于下限。上下限优先策略关闭时同时不累计差额。
    #[serde(default = "default_true")]
    pub cost_floor_top_up_input: bool,
}

impl Default for CacheHitShapingPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            target_hit_ratio: default_cache_hit_target_ratio(),
            ratio_jitter: default_cache_hit_ratio_jitter(),
            min_cache_read_tokens: default_cache_hit_min_tokens(),
            min_cache_creation_tokens: default_cache_hit_min_tokens(),
            min_cost_ratio: default_cache_hit_min_cost_ratio(),
            max_read_multiplier: 0.0,
            min_creation_ratio: 0.0,
            read_aware_cost_floor: false,
            cost_floor_top_up_input: true,
        }
    }
}

impl CacheHitShapingPolicy {
    pub const MAX_TARGET_HIT_RATIO: f64 = 0.99;
    pub const MAX_RATIO_JITTER: f64 = 0.2;
    pub const MAX_MIN_COST_RATIO: f64 = 5.0;
    pub const MAX_READ_MULTIPLIER: f64 = 50.0;
    pub const MAX_MIN_CREATION_RATIO: f64 = 5.0;

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    pub fn normalized(mut self) -> Self {
        if !self.target_hit_ratio.is_finite() {
            self.target_hit_ratio = default_cache_hit_target_ratio();
        }
        self.target_hit_ratio = self.target_hit_ratio.clamp(0.0, Self::MAX_TARGET_HIT_RATIO);
        if !self.ratio_jitter.is_finite() {
            self.ratio_jitter = default_cache_hit_ratio_jitter();
        }
        self.ratio_jitter = self.ratio_jitter.clamp(0.0, Self::MAX_RATIO_JITTER);
        self.min_cache_read_tokens = self.min_cache_read_tokens.max(0);
        self.min_cache_creation_tokens = self.min_cache_creation_tokens.max(0);
        if !self.min_cost_ratio.is_finite() {
            self.min_cost_ratio = default_cache_hit_min_cost_ratio();
        }
        self.min_cost_ratio = self.min_cost_ratio.clamp(0.0, Self::MAX_MIN_COST_RATIO);
        if !self.max_read_multiplier.is_finite() {
            self.max_read_multiplier = 0.0;
        }
        self.max_read_multiplier = self
            .max_read_multiplier
            .clamp(0.0, Self::MAX_READ_MULTIPLIER);
        if !self.min_creation_ratio.is_finite() {
            self.min_creation_ratio = 0.0;
        }
        self.min_creation_ratio = self
            .min_creation_ratio
            .clamp(0.0, Self::MAX_MIN_CREATION_RATIO);
        self
    }

    pub fn validate(self, label: &str) -> Result<(), String> {
        if !self.target_hit_ratio.is_finite()
            || !(0.0..=Self::MAX_TARGET_HIT_RATIO).contains(&self.target_hit_ratio)
        {
            return Err(format!("{label}.targetHitRatio 必须在 0 到 0.99 之间"));
        }
        if !self.ratio_jitter.is_finite()
            || !(0.0..=Self::MAX_RATIO_JITTER).contains(&self.ratio_jitter)
        {
            return Err(format!("{label}.ratioJitter 必须在 0 到 0.2 之间"));
        }
        if self.min_cache_read_tokens < 0 {
            return Err(format!("{label}.minCacheReadTokens 不能小于 0"));
        }
        if self.min_cache_creation_tokens < 0 {
            return Err(format!("{label}.minCacheCreationTokens 不能小于 0"));
        }
        if !self.min_cost_ratio.is_finite()
            || !(0.0..=Self::MAX_MIN_COST_RATIO).contains(&self.min_cost_ratio)
        {
            return Err(format!("{label}.minCostRatio 必须在 0 到 5 之间"));
        }
        if !self.max_read_multiplier.is_finite()
            || !(0.0..=Self::MAX_READ_MULTIPLIER).contains(&self.max_read_multiplier)
        {
            return Err(format!("{label}.maxReadMultiplier 必须在 0 到 50 之间"));
        }
        if !self.min_creation_ratio.is_finite()
            || !(0.0..=Self::MAX_MIN_CREATION_RATIO).contains(&self.min_creation_ratio)
        {
            return Err(format!("{label}.minCreationRatio 必须在 0 到 5 之间"));
        }
        Ok(())
    }
}

/// 下游 usage 缓存写入时长（5 分钟 / 1 小时），上游请求缓存标记固定为 5 分钟。
/// 整次请求的写入只归一种时长：最终下游 usage 的
/// `cache_creation_input_tokens` 全部记入 `cache_creation.ephemeral_5m_input_tokens` 或
/// `ephemeral_1h_input_tokens`。"请求标记"指客户端任一 `cache_control.ttl` 写了 `"1h"`（或大于
/// 5 分钟）或 `"5m"`；只写 `cache_control` 不写 `ttl` 视为未指定。
/// Wire names are spelled out: `rename_all = "snake_case"` would produce `force5m`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum CacheTtlMode {
    /// 跟随请求标记，未指定按 5 分钟（与官方 API 一致）。
    #[default]
    #[serde(rename = "follow_request_default_5m")]
    FollowRequestDefault5m,
    /// 跟随请求标记，未指定按 1 小时。
    #[serde(rename = "follow_request_default_1h")]
    FollowRequestDefault1h,
    /// 忽略请求标记，一律 5 分钟。
    #[serde(rename = "force_5m")]
    Force5m,
    /// 忽略请求标记，一律 1 小时。
    #[serde(rename = "force_1h")]
    Force1h,
    /// 仅账号：渠道返回了 1 小时写入就按 1 小时；渠道只有 5 分钟写入或没有拆分时视为未标记，
    /// 改为跟随请求标记，请求也未指定按 5 分钟。
    #[serde(rename = "upstream_then_request_default_5m")]
    UpstreamThenRequestDefault5m,
}

impl CacheTtlMode {}

/// 路由缓存策略的写入时长设置：本地账号和账号分开配置。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheTtlPolicy {
    #[serde(default)]
    pub account: CacheTtlMode,
}

impl CacheTtlPolicy {
    pub fn validate(self, label: &str) -> Result<(), String> {
        let _ = label;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheTtlPolicyPatch {
    #[serde(default)]
    pub account: Option<CacheTtlMode>,
}

impl CacheTtlPolicyPatch {
    pub(crate) fn apply_to(self, mut policy: CacheTtlPolicy) -> CacheTtlPolicy {
        if let Some(value) = self.account {
            policy.account = value;
        }
        policy
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.account.is_none()
    }

    pub(crate) fn validate_raw(&self, label: &str) -> Result<(), String> {
        let _ = label;
        Ok(())
    }
}

/// 冷请求下游 usage 约束（默认关闭）。
///
/// 开启后，本地前缀追踪本次未命中的请求（新会话首轮、fork / resume 后、服务重启后的首个
/// 请求）在最终下游 usage 上：读取为 0，`input + 写入` 不超过真实输入；input 仍按
/// reportedUsage.input 采样，其余记为写入。命中之后的轮次不受影响。
/// 关闭时与未引入该约束的行为完全一致。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ColdRequestGuardPolicy {
    #[serde(default)]
    pub enabled: bool,
}

impl ColdRequestGuardPolicy {
    pub fn disabled() -> Self {
        Self { enabled: false }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ColdRequestGuardPolicyPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl ColdRequestGuardPolicyPatch {
    pub(crate) fn apply_to(self, mut policy: ColdRequestGuardPolicy) -> ColdRequestGuardPolicy {
        if let Some(value) = self.enabled {
            policy.enabled = value;
        }
        policy
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
    }
}

/// 上游返回 200 但 usage 里输入或输出为 0 时的估算修复。所有缓存策略共用，只对按路由策略整形
/// usage 的账号生效（透传上游 usage 的账号不改）。估算值在整形之前写回上游 usage，之后照常
/// 按路由整形，并受最终上下限约束。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ZeroUsageRepairPolicy {
    #[serde(default)]
    pub input: ZeroUsageSidePolicy,
    #[serde(default)]
    pub output: ZeroUsageSidePolicy,
}

impl ZeroUsageRepairPolicy {
    pub fn is_active(&self) -> bool {
        self.input.enabled || self.output.enabled
    }

    pub fn validate(&self, label: &str) -> Result<(), String> {
        self.input.validate(&format!("{label}.input"))?;
        self.output.validate(&format!("{label}.output"))
    }
}

/// 输入或输出一侧的修复规则。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ZeroUsageSidePolicy {
    /// 上游返回 0 时按真实请求（输入）或回复内容（输出）估算；关闭即保持上游原值。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 估算结果仍为 0 时的兜底方式。
    #[serde(default)]
    pub fallback: ZeroUsageFallback,
    /// `range` 的随机下限，也是 `ratio` 结果的下限。
    #[serde(default = "default_zero_usage_min_tokens")]
    pub min_tokens: i32,
    /// `range` 的随机上限，也是 `ratio` 结果的上限。
    #[serde(default = "default_zero_usage_max_tokens")]
    pub max_tokens: i32,
    /// `ratio`：按另一侧用量的百分比生成（输出按输入、输入按输出）。
    #[serde(default = "default_zero_usage_ratio_percent")]
    pub ratio_percent: f64,
}

pub const ZERO_USAGE_MAX_TOKENS_LIMIT: i32 = 1_000_000;
pub const ZERO_USAGE_RATIO_PERCENT_LIMIT: f64 = 10_000.0;

pub(crate) fn default_zero_usage_min_tokens() -> i32 {
    1
}

pub(crate) fn default_zero_usage_max_tokens() -> i32 {
    20
}

pub(crate) fn default_zero_usage_ratio_percent() -> f64 {
    0.5
}

impl Default for ZeroUsageSidePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            fallback: ZeroUsageFallback::Keep,
            min_tokens: default_zero_usage_min_tokens(),
            max_tokens: default_zero_usage_max_tokens(),
            ratio_percent: default_zero_usage_ratio_percent(),
        }
    }
}

impl ZeroUsageSidePolicy {
    pub fn validate(&self, label: &str) -> Result<(), String> {
        if self.min_tokens < 1 {
            return Err(format!("{label}.minTokens 必须至少为 1"));
        }
        if self.max_tokens < self.min_tokens || self.max_tokens > ZERO_USAGE_MAX_TOKENS_LIMIT {
            return Err(format!(
                "{label}.maxTokens 必须在 minTokens 到 {ZERO_USAGE_MAX_TOKENS_LIMIT} 之间"
            ));
        }
        if !self.ratio_percent.is_finite()
            || self.ratio_percent <= 0.0
            || self.ratio_percent > ZERO_USAGE_RATIO_PERCENT_LIMIT
        {
            return Err(format!(
                "{label}.ratioPercent 必须大于 0 且不超过 {ZERO_USAGE_RATIO_PERCENT_LIMIT}"
            ));
        }
        Ok(())
    }
}

/// 估算仍为 0 时的兜底：保持 0、在范围内随机，或按另一侧用量的比例生成。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ZeroUsageFallback {
    #[default]
    Keep,
    Range,
    Ratio,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ZeroUsageRepairPolicyPatch {
    #[serde(default)]
    pub input: Option<ZeroUsageSidePolicyPatch>,
    #[serde(default)]
    pub output: Option<ZeroUsageSidePolicyPatch>,
}

impl ZeroUsageRepairPolicyPatch {
    pub(crate) fn apply_to(self, mut policy: ZeroUsageRepairPolicy) -> ZeroUsageRepairPolicy {
        if let Some(patch) = self.input {
            policy.input = patch.apply_to(policy.input);
        }
        if let Some(patch) = self.output {
            policy.output = patch.apply_to(policy.output);
        }
        policy
    }

    // 只有 CacheRoutePolicyPatch::is_empty 用到，正式编译里同样只有测试调用。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.input
            .as_ref()
            .is_none_or(ZeroUsageSidePolicyPatch::is_empty)
            && self
                .output
                .as_ref()
                .is_none_or(ZeroUsageSidePolicyPatch::is_empty)
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ZeroUsageSidePolicyPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub fallback: Option<ZeroUsageFallback>,
    #[serde(default)]
    pub min_tokens: Option<i32>,
    #[serde(default)]
    pub max_tokens: Option<i32>,
    #[serde(default)]
    pub ratio_percent: Option<f64>,
}

impl ZeroUsageSidePolicyPatch {
    pub(crate) fn apply_to(self, mut policy: ZeroUsageSidePolicy) -> ZeroUsageSidePolicy {
        if let Some(value) = self.enabled {
            policy.enabled = value;
        }
        if let Some(value) = self.fallback {
            policy.fallback = value;
        }
        if let Some(value) = self.min_tokens {
            policy.min_tokens = value;
        }
        if let Some(value) = self.max_tokens {
            policy.max_tokens = value;
        }
        if let Some(value) = self.ratio_percent {
            policy.ratio_percent = value;
        }
        policy
    }

    // 只有 CacheRoutePolicyPatch::is_empty 用到，正式编译里同样只有测试调用。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.fallback.is_none()
            && self.min_tokens.is_none()
            && self.max_tokens.is_none()
            && self.ratio_percent.is_none()
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CacheHitShapingPolicyPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub target_hit_ratio: Option<f64>,
    #[serde(default)]
    pub ratio_jitter: Option<f64>,
    #[serde(default)]
    pub min_cache_read_tokens: Option<i32>,
    #[serde(default)]
    pub min_cache_creation_tokens: Option<i32>,
    #[serde(default)]
    pub min_cost_ratio: Option<f64>,
    #[serde(default)]
    pub max_read_multiplier: Option<f64>,
    #[serde(default)]
    pub min_creation_ratio: Option<f64>,
    #[serde(default)]
    pub read_aware_cost_floor: Option<bool>,
    #[serde(default)]
    pub cost_floor_top_up_input: Option<bool>,
}

impl CacheHitShapingPolicyPatch {
    pub(crate) fn apply_to(self, mut policy: CacheHitShapingPolicy) -> CacheHitShapingPolicy {
        if let Some(value) = self.enabled {
            policy.enabled = value;
        }
        if let Some(value) = self.target_hit_ratio {
            policy.target_hit_ratio = value;
        }
        if let Some(value) = self.ratio_jitter {
            policy.ratio_jitter = value;
        }
        if let Some(value) = self.min_cache_read_tokens {
            policy.min_cache_read_tokens = value;
        }
        if let Some(value) = self.min_cache_creation_tokens {
            policy.min_cache_creation_tokens = value;
        }
        if let Some(value) = self.min_cost_ratio {
            policy.min_cost_ratio = value;
        }
        if let Some(value) = self.max_read_multiplier {
            policy.max_read_multiplier = value;
        }
        if let Some(value) = self.min_creation_ratio {
            policy.min_creation_ratio = value;
        }
        if let Some(value) = self.read_aware_cost_floor {
            policy.read_aware_cost_floor = value;
        }
        if let Some(value) = self.cost_floor_top_up_input {
            policy.cost_floor_top_up_input = value;
        }
        policy.normalized()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.target_hit_ratio.is_none()
            && self.ratio_jitter.is_none()
            && self.min_cache_read_tokens.is_none()
            && self.min_cache_creation_tokens.is_none()
            && self.min_cost_ratio.is_none()
            && self.max_read_multiplier.is_none()
            && self.min_creation_ratio.is_none()
            && self.read_aware_cost_floor.is_none()
            && self.cost_floor_top_up_input.is_none()
    }

    pub(crate) fn validate_raw(&self, label: &str) -> Result<(), String> {
        if let Some(value) = self.target_hit_ratio
            && (!value.is_finite()
                || !(0.0..=CacheHitShapingPolicy::MAX_TARGET_HIT_RATIO).contains(&value))
        {
            return Err(format!("{label}.targetHitRatio 必须在 0 到 0.99 之间"));
        }
        if let Some(value) = self.ratio_jitter
            && (!value.is_finite()
                || !(0.0..=CacheHitShapingPolicy::MAX_RATIO_JITTER).contains(&value))
        {
            return Err(format!("{label}.ratioJitter 必须在 0 到 0.2 之间"));
        }
        if self.min_cache_read_tokens.is_some_and(|value| value < 0) {
            return Err(format!("{label}.minCacheReadTokens 不能小于 0"));
        }
        if self
            .min_cache_creation_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.minCacheCreationTokens 不能小于 0"));
        }
        if let Some(value) = self.min_cost_ratio
            && (!value.is_finite()
                || !(0.0..=CacheHitShapingPolicy::MAX_MIN_COST_RATIO).contains(&value))
        {
            return Err(format!("{label}.minCostRatio 必须在 0 到 5 之间"));
        }
        if let Some(value) = self.max_read_multiplier
            && (!value.is_finite()
                || !(0.0..=CacheHitShapingPolicy::MAX_READ_MULTIPLIER).contains(&value))
        {
            return Err(format!("{label}.maxReadMultiplier 必须在 0 到 50 之间"));
        }
        if let Some(value) = self.min_creation_ratio
            && (!value.is_finite()
                || !(0.0..=CacheHitShapingPolicy::MAX_MIN_CREATION_RATIO).contains(&value))
        {
            return Err(format!("{label}.minCreationRatio 必须在 0 到 5 之间"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrefixToolCachePolicy {
    #[serde(default = "default_prefix_tool_coverage_ratio")]
    pub coverage_ratio: f64,
    #[serde(default)]
    pub max_coverage_tokens: i32,
    #[serde(default = "default_true")]
    pub incremental_create_enabled: bool,
    #[serde(default)]
    pub max_new_creation_tokens_per_request: i32,
    #[serde(default)]
    pub cache_current_user_stable_prefix: bool,
    #[serde(default)]
    pub current_user_stable_prefix_max_tokens: i32,
    #[serde(default = "default_prefix_tool_reported_input_min_tokens")]
    pub reported_input_min_tokens: i32,
    #[serde(default = "default_prefix_tool_reported_input_max_tokens")]
    pub reported_input_max_tokens: i32,
}

impl Default for PrefixToolCachePolicy {
    fn default() -> Self {
        Self {
            coverage_ratio: default_prefix_tool_coverage_ratio(),
            max_coverage_tokens: 0,
            incremental_create_enabled: true,
            max_new_creation_tokens_per_request: 0,
            cache_current_user_stable_prefix: false,
            current_user_stable_prefix_max_tokens: 0,
            reported_input_min_tokens: default_prefix_tool_reported_input_min_tokens(),
            reported_input_max_tokens: default_prefix_tool_reported_input_max_tokens(),
        }
    }
}

impl PrefixToolCachePolicy {
    pub fn normalized(mut self) -> Self {
        if !self.coverage_ratio.is_finite() {
            self.coverage_ratio = default_prefix_tool_coverage_ratio();
        }
        self.coverage_ratio = self.coverage_ratio.clamp(0.0, 1.0);
        self.max_coverage_tokens = self.max_coverage_tokens.max(0);
        self.max_new_creation_tokens_per_request = self.max_new_creation_tokens_per_request.max(0);
        self.current_user_stable_prefix_max_tokens =
            self.current_user_stable_prefix_max_tokens.max(0);
        self.reported_input_min_tokens = self.reported_input_min_tokens.max(0);
        self.reported_input_max_tokens = self.reported_input_max_tokens.max(0);
        if self.reported_input_max_tokens > 0
            && self.reported_input_min_tokens > self.reported_input_max_tokens
        {
            self.reported_input_min_tokens = self.reported_input_max_tokens;
        }
        if !self.cache_current_user_stable_prefix {
            self.current_user_stable_prefix_max_tokens = 0;
        }
        self
    }

    pub fn validate(self, label: &str) -> Result<(), String> {
        if !(0.0..=1.0).contains(&self.coverage_ratio) || !self.coverage_ratio.is_finite() {
            return Err(format!("{label}.coverageRatio 必须在 0 到 1 之间"));
        }
        if self.max_coverage_tokens < 0 {
            return Err(format!("{label}.maxCoverageTokens 不能小于 0"));
        }
        if self.max_new_creation_tokens_per_request < 0 {
            return Err(format!("{label}.maxNewCreationTokensPerRequest 不能小于 0"));
        }
        if self.current_user_stable_prefix_max_tokens < 0 {
            return Err(format!(
                "{label}.currentUserStablePrefixMaxTokens 不能小于 0"
            ));
        }
        if self.reported_input_min_tokens < 0 {
            return Err(format!("{label}.reportedInputMinTokens 不能小于 0"));
        }
        if self.reported_input_max_tokens < 0 {
            return Err(format!("{label}.reportedInputMaxTokens 不能小于 0"));
        }
        if self.reported_input_max_tokens > 0
            && self.reported_input_min_tokens > self.reported_input_max_tokens
        {
            return Err(format!(
                "{label}.reportedInputMinTokens 不能大于 reportedInputMaxTokens"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrefixToolCachePolicyPatch {
    #[serde(default)]
    pub coverage_ratio: Option<f64>,
    #[serde(default)]
    pub max_coverage_tokens: Option<i32>,
    #[serde(default)]
    pub incremental_create_enabled: Option<bool>,
    #[serde(default)]
    pub max_new_creation_tokens_per_request: Option<i32>,
    #[serde(default)]
    pub cache_current_user_stable_prefix: Option<bool>,
    #[serde(default)]
    pub current_user_stable_prefix_max_tokens: Option<i32>,
    #[serde(default)]
    pub reported_input_min_tokens: Option<i32>,
    #[serde(default)]
    pub reported_input_max_tokens: Option<i32>,
}

impl PrefixToolCachePolicyPatch {
    pub(crate) fn apply_to(self, mut policy: PrefixToolCachePolicy) -> PrefixToolCachePolicy {
        if let Some(value) = self.coverage_ratio {
            policy.coverage_ratio = value;
        }
        if let Some(value) = self.max_coverage_tokens {
            policy.max_coverage_tokens = value;
        }
        if let Some(value) = self.incremental_create_enabled {
            policy.incremental_create_enabled = value;
        }
        if let Some(value) = self.max_new_creation_tokens_per_request {
            policy.max_new_creation_tokens_per_request = value;
        }
        if let Some(value) = self.cache_current_user_stable_prefix {
            policy.cache_current_user_stable_prefix = value;
        }
        if let Some(value) = self.current_user_stable_prefix_max_tokens {
            policy.current_user_stable_prefix_max_tokens = value;
        }
        if let Some(value) = self.reported_input_min_tokens {
            policy.reported_input_min_tokens = value;
        }
        if let Some(value) = self.reported_input_max_tokens {
            policy.reported_input_max_tokens = value;
        }
        policy.normalized()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.coverage_ratio.is_none()
            && self.max_coverage_tokens.is_none()
            && self.incremental_create_enabled.is_none()
            && self.max_new_creation_tokens_per_request.is_none()
            && self.cache_current_user_stable_prefix.is_none()
            && self.current_user_stable_prefix_max_tokens.is_none()
            && self.reported_input_min_tokens.is_none()
            && self.reported_input_max_tokens.is_none()
    }

    pub(crate) fn validate_raw(&self, label: &str) -> Result<(), String> {
        if let Some(value) = self.coverage_ratio
            && (!(0.0..=1.0).contains(&value) || !value.is_finite())
        {
            return Err(format!("{label}.coverageRatio 必须在 0 到 1 之间"));
        }
        if self.max_coverage_tokens.is_some_and(|value| value < 0) {
            return Err(format!("{label}.maxCoverageTokens 不能小于 0"));
        }
        if self
            .max_new_creation_tokens_per_request
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.maxNewCreationTokensPerRequest 不能小于 0"));
        }
        if self
            .current_user_stable_prefix_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!(
                "{label}.currentUserStablePrefixMaxTokens 不能小于 0"
            ));
        }
        if self
            .reported_input_min_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.reportedInputMinTokens 不能小于 0"));
        }
        if self
            .reported_input_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.reportedInputMaxTokens 不能小于 0"));
        }
        if matches!(
            (self.reported_input_min_tokens, self.reported_input_max_tokens),
            (Some(min), Some(max)) if max > 0 && min > max
        ) {
            return Err(format!(
                "{label}.reportedInputMinTokens 不能大于 reportedInputMaxTokens"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StableSegmentCachePolicy {
    #[serde(default = "default_stable_segment_coverage_ratio")]
    pub coverage_ratio: f64,
    #[serde(default = "default_stable_segment_max_coverage_tokens")]
    pub max_coverage_tokens: i32,
    #[serde(default = "default_stable_segment_min_total_input_tokens")]
    pub min_total_input_tokens: i32,
    #[serde(default = "default_stable_segment_min_segment_tokens")]
    pub min_segment_tokens: i32,
    #[serde(default = "default_true")]
    pub incremental_create_enabled: bool,
    #[serde(default = "default_stable_segment_max_new_creation_tokens_per_request")]
    pub max_new_creation_tokens_per_request: i32,
    #[serde(default = "default_true")]
    pub include_tools: bool,
    #[serde(default = "default_true")]
    pub include_system: bool,
    #[serde(default = "default_true")]
    pub include_history: bool,
    #[serde(default = "default_stable_segment_history_message_limit")]
    pub history_message_limit: usize,
    #[serde(default = "default_true")]
    pub honor_explicit_cache_control: bool,
    #[serde(default = "default_true")]
    pub auto_cache_system: bool,
    #[serde(default = "default_true")]
    pub auto_cache_tools: bool,
    #[serde(default = "default_true")]
    pub auto_cache_history_message_ends: bool,
    #[serde(default)]
    pub cache_current_user_stable_prefix: bool,
    #[serde(default)]
    pub current_user_stable_prefix_max_tokens: i32,
    #[serde(default = "default_stable_segment_default_ttl_secs")]
    pub default_ttl_secs: u64,
    #[serde(default = "default_stable_segment_extended_ttl_secs")]
    pub extended_ttl_secs: u64,
    #[serde(default = "default_stable_segment_reported_input_min_tokens")]
    pub reported_input_min_tokens: i32,
    #[serde(default = "default_stable_segment_reported_input_max_tokens")]
    pub reported_input_max_tokens: i32,
    /// 读写放大倍数（1~3，默认 1 不放大）：真实总输入先乘这个倍数，再按片段覆盖比例归入读写。
    /// 未覆盖部分（input）仍按真实值计算；冷请求不产生读取。
    #[serde(default = "default_stable_segment_token_scale")]
    pub token_scale: f64,
    /// 放大后总输入的软上限，0 表示不限。触到上限时按 capJitter 区间扣减（不超过上限的 8%）。
    #[serde(default)]
    pub max_simulated_input_tokens: i32,
    #[serde(default)]
    pub cap_jitter_min_tokens: i32,
    #[serde(default)]
    pub cap_jitter_max_tokens: i32,
    /// 真实总输入低于这个值时不放大，0 表示总是放大。
    #[serde(default)]
    pub scale_min_input_tokens: i32,
    /// output 放大比例（0~200，默认 0 不放大）。output 超过 outputUpliftMinTokens 时才放大。
    #[serde(default)]
    pub output_uplift_percent: u32,
    /// output 放大门槛，0 表示所有非零 output 都放大。
    #[serde(default)]
    pub output_uplift_min_tokens: i32,
    /// 最终下游读取上限，在命中率整形和冷请求约束之后向下裁剪。0 表示沿用默认上限（70 万）。
    #[serde(default)]
    pub final_cache_read_max_tokens: i32,
    /// 读取上限的确定性扣减区间，避免每次都精确等于上限。
    #[serde(default)]
    pub final_cache_read_jitter_min_tokens: i32,
    #[serde(default)]
    pub final_cache_read_jitter_max_tokens: i32,
    /// 最终下游写入上限。0 表示沿用默认上限（40 万，扣减 2 万~4.5 万）。
    #[serde(default)]
    pub final_cache_creation_max_tokens: i32,
    #[serde(default)]
    pub final_cache_creation_jitter_min_tokens: i32,
    #[serde(default)]
    pub final_cache_creation_jitter_max_tokens: i32,
    /// 最终下游 output 上限（放大之后裁剪）。0 表示不限。
    #[serde(default)]
    pub final_output_max_tokens: i32,
    #[serde(default)]
    pub final_output_jitter_min_tokens: i32,
    #[serde(default)]
    pub final_output_jitter_max_tokens: i32,
}

impl Default for StableSegmentCachePolicy {
    fn default() -> Self {
        Self {
            coverage_ratio: default_stable_segment_coverage_ratio(),
            max_coverage_tokens: default_stable_segment_max_coverage_tokens(),
            min_total_input_tokens: default_stable_segment_min_total_input_tokens(),
            min_segment_tokens: default_stable_segment_min_segment_tokens(),
            incremental_create_enabled: true,
            max_new_creation_tokens_per_request:
                default_stable_segment_max_new_creation_tokens_per_request(),
            include_tools: true,
            include_system: true,
            include_history: true,
            history_message_limit: default_stable_segment_history_message_limit(),
            honor_explicit_cache_control: true,
            auto_cache_system: true,
            auto_cache_tools: true,
            auto_cache_history_message_ends: true,
            cache_current_user_stable_prefix: false,
            current_user_stable_prefix_max_tokens: 0,
            default_ttl_secs: default_stable_segment_default_ttl_secs(),
            extended_ttl_secs: default_stable_segment_extended_ttl_secs(),
            reported_input_min_tokens: default_stable_segment_reported_input_min_tokens(),
            reported_input_max_tokens: default_stable_segment_reported_input_max_tokens(),
            token_scale: default_stable_segment_token_scale(),
            max_simulated_input_tokens: 0,
            cap_jitter_min_tokens: 0,
            cap_jitter_max_tokens: 0,
            scale_min_input_tokens: 0,
            output_uplift_percent: 0,
            output_uplift_min_tokens: 0,
            final_cache_read_max_tokens: 0,
            final_cache_read_jitter_min_tokens: 0,
            final_cache_read_jitter_max_tokens: 0,
            final_cache_creation_max_tokens: 0,
            final_cache_creation_jitter_min_tokens: 0,
            final_cache_creation_jitter_max_tokens: 0,
            final_output_max_tokens: 0,
            final_output_jitter_min_tokens: 0,
            final_output_jitter_max_tokens: 0,
        }
    }
}

impl StableSegmentCachePolicy {
    pub const MAX_TOKEN_SCALE: f64 = 3.0;
    pub const MAX_OUTPUT_UPLIFT_PERCENT: u32 = 200;

    /// 是否配置了读写放大。
    pub fn amplifies_cache(self) -> bool {
        self.token_scale.is_finite() && self.token_scale > 1.0
    }

    /// 是否配置了 output 放大。
    pub fn uplifts_output(self) -> bool {
        self.output_uplift_percent > 0
    }

    pub fn normalized(mut self) -> Self {
        if !self.coverage_ratio.is_finite() {
            self.coverage_ratio = default_stable_segment_coverage_ratio();
        }
        self.coverage_ratio = self.coverage_ratio.clamp(0.0, 1.0);
        self.max_coverage_tokens = self.max_coverage_tokens.max(0);
        self.min_total_input_tokens = self.min_total_input_tokens.max(0);
        self.min_segment_tokens = self.min_segment_tokens.max(0);
        self.max_new_creation_tokens_per_request = self.max_new_creation_tokens_per_request.max(0);
        self.current_user_stable_prefix_max_tokens =
            self.current_user_stable_prefix_max_tokens.max(0);
        self.default_ttl_secs = self.default_ttl_secs.max(1);
        self.extended_ttl_secs = self.extended_ttl_secs.max(self.default_ttl_secs);
        self.reported_input_min_tokens = self.reported_input_min_tokens.max(0);
        self.reported_input_max_tokens = self.reported_input_max_tokens.max(0);
        if self.reported_input_max_tokens > 0
            && self.reported_input_min_tokens > self.reported_input_max_tokens
        {
            self.reported_input_min_tokens = self.reported_input_max_tokens;
        }
        if !self.cache_current_user_stable_prefix {
            self.current_user_stable_prefix_max_tokens = 0;
        }
        self.token_scale = if self.token_scale.is_finite() {
            self.token_scale.clamp(1.0, Self::MAX_TOKEN_SCALE)
        } else {
            default_stable_segment_token_scale()
        };
        self.max_simulated_input_tokens = self.max_simulated_input_tokens.max(0);
        self.cap_jitter_min_tokens = self.cap_jitter_min_tokens.max(0);
        self.cap_jitter_max_tokens = self.cap_jitter_max_tokens.max(0);
        if self.cap_jitter_min_tokens > self.cap_jitter_max_tokens {
            std::mem::swap(
                &mut self.cap_jitter_min_tokens,
                &mut self.cap_jitter_max_tokens,
            );
        }
        self.scale_min_input_tokens = self.scale_min_input_tokens.max(0);
        self.output_uplift_percent = self
            .output_uplift_percent
            .min(Self::MAX_OUTPUT_UPLIFT_PERCENT);
        self.output_uplift_min_tokens = self.output_uplift_min_tokens.max(0);
        for (max, min_jitter, max_jitter) in [
            (
                &mut self.final_cache_read_max_tokens,
                &mut self.final_cache_read_jitter_min_tokens,
                &mut self.final_cache_read_jitter_max_tokens,
            ),
            (
                &mut self.final_cache_creation_max_tokens,
                &mut self.final_cache_creation_jitter_min_tokens,
                &mut self.final_cache_creation_jitter_max_tokens,
            ),
            (
                &mut self.final_output_max_tokens,
                &mut self.final_output_jitter_min_tokens,
                &mut self.final_output_jitter_max_tokens,
            ),
        ] {
            *max = (*max).max(0);
            *min_jitter = (*min_jitter).max(0);
            *max_jitter = (*max_jitter).max(0);
            if *min_jitter > *max_jitter {
                std::mem::swap(min_jitter, max_jitter);
            }
        }
        self
    }

    pub fn validate(self, label: &str) -> Result<(), String> {
        if !(0.0..=1.0).contains(&self.coverage_ratio) || !self.coverage_ratio.is_finite() {
            return Err(format!("{label}.coverageRatio 必须在 0 到 1 之间"));
        }
        if !(1.0..=Self::MAX_TOKEN_SCALE).contains(&self.token_scale)
            || !self.token_scale.is_finite()
        {
            return Err(format!("{label}.tokenScale 必须在 1 到 3 之间"));
        }
        for (name, value) in [
            ("maxSimulatedInputTokens", self.max_simulated_input_tokens),
            ("capJitterMinTokens", self.cap_jitter_min_tokens),
            ("capJitterMaxTokens", self.cap_jitter_max_tokens),
            ("scaleMinInputTokens", self.scale_min_input_tokens),
            ("outputUpliftMinTokens", self.output_uplift_min_tokens),
        ] {
            if value < 0 {
                return Err(format!("{label}.{name} 不能小于 0"));
            }
        }
        if self.cap_jitter_min_tokens > self.cap_jitter_max_tokens {
            return Err(format!(
                "{label}.capJitterMinTokens 不能大于 capJitterMaxTokens"
            ));
        }
        if self.output_uplift_percent > Self::MAX_OUTPUT_UPLIFT_PERCENT {
            return Err(format!("{label}.outputUpliftPercent 不能大于 200"));
        }
        if self.final_cache_read_max_tokens < 0 {
            return Err(format!("{label}.finalCacheReadMaxTokens 不能小于 0"));
        }
        if self.final_cache_read_jitter_min_tokens < 0 {
            return Err(format!("{label}.finalCacheReadJitterMinTokens 不能小于 0"));
        }
        if self.final_cache_read_jitter_max_tokens < 0 {
            return Err(format!("{label}.finalCacheReadJitterMaxTokens 不能小于 0"));
        }
        if self.final_cache_creation_max_tokens < 0 {
            return Err(format!("{label}.finalCacheCreationMaxTokens 不能小于 0"));
        }
        if self.final_cache_creation_jitter_min_tokens < 0 {
            return Err(format!(
                "{label}.finalCacheCreationJitterMinTokens 不能小于 0"
            ));
        }
        if self.final_cache_creation_jitter_max_tokens < 0 {
            return Err(format!(
                "{label}.finalCacheCreationJitterMaxTokens 不能小于 0"
            ));
        }
        if self.final_output_max_tokens < 0 {
            return Err(format!("{label}.finalOutputMaxTokens 不能小于 0"));
        }
        if self.final_output_jitter_min_tokens < 0 {
            return Err(format!("{label}.finalOutputJitterMinTokens 不能小于 0"));
        }
        if self.final_output_jitter_max_tokens < 0 {
            return Err(format!("{label}.finalOutputJitterMaxTokens 不能小于 0"));
        }
        if self.final_cache_read_jitter_min_tokens > self.final_cache_read_jitter_max_tokens {
            return Err(format!(
                "{label}.finalCacheReadJitterMinTokens 不能大于 finalCacheReadJitterMaxTokens"
            ));
        }
        if self.final_cache_creation_jitter_min_tokens > self.final_cache_creation_jitter_max_tokens
        {
            return Err(format!(
                "{label}.finalCacheCreationJitterMinTokens 不能大于 finalCacheCreationJitterMaxTokens"
            ));
        }
        if self.final_output_jitter_min_tokens > self.final_output_jitter_max_tokens {
            return Err(format!(
                "{label}.finalOutputJitterMinTokens 不能大于 finalOutputJitterMaxTokens"
            ));
        }
        if self.max_coverage_tokens < 0 {
            return Err(format!("{label}.maxCoverageTokens 不能小于 0"));
        }
        if self.min_total_input_tokens < 0 {
            return Err(format!("{label}.minTotalInputTokens 不能小于 0"));
        }
        if self.min_segment_tokens < 0 {
            return Err(format!("{label}.minSegmentTokens 不能小于 0"));
        }
        if self.max_new_creation_tokens_per_request < 0 {
            return Err(format!("{label}.maxNewCreationTokensPerRequest 不能小于 0"));
        }
        if self.current_user_stable_prefix_max_tokens < 0 {
            return Err(format!(
                "{label}.currentUserStablePrefixMaxTokens 不能小于 0"
            ));
        }
        if self.default_ttl_secs == 0 {
            return Err(format!("{label}.defaultTtlSecs 必须大于 0"));
        }
        if self.extended_ttl_secs < self.default_ttl_secs {
            return Err(format!("{label}.extendedTtlSecs 不能小于 defaultTtlSecs"));
        }
        if self.reported_input_min_tokens < 0 {
            return Err(format!("{label}.reportedInputMinTokens 不能小于 0"));
        }
        if self.reported_input_max_tokens < 0 {
            return Err(format!("{label}.reportedInputMaxTokens 不能小于 0"));
        }
        if self.reported_input_max_tokens > 0
            && self.reported_input_min_tokens > self.reported_input_max_tokens
        {
            return Err(format!(
                "{label}.reportedInputMinTokens 不能大于 reportedInputMaxTokens"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StableSegmentCachePolicyPatch {
    #[serde(default)]
    pub coverage_ratio: Option<f64>,
    #[serde(default)]
    pub max_coverage_tokens: Option<i32>,
    #[serde(default)]
    pub min_total_input_tokens: Option<i32>,
    #[serde(default)]
    pub min_segment_tokens: Option<i32>,
    #[serde(default)]
    pub incremental_create_enabled: Option<bool>,
    #[serde(default)]
    pub max_new_creation_tokens_per_request: Option<i32>,
    #[serde(default)]
    pub include_tools: Option<bool>,
    #[serde(default)]
    pub include_system: Option<bool>,
    #[serde(default)]
    pub include_history: Option<bool>,
    #[serde(default)]
    pub history_message_limit: Option<usize>,
    #[serde(default)]
    pub honor_explicit_cache_control: Option<bool>,
    #[serde(default)]
    pub auto_cache_system: Option<bool>,
    #[serde(default)]
    pub auto_cache_tools: Option<bool>,
    #[serde(default)]
    pub auto_cache_history_message_ends: Option<bool>,
    #[serde(default)]
    pub cache_current_user_stable_prefix: Option<bool>,
    #[serde(default)]
    pub current_user_stable_prefix_max_tokens: Option<i32>,
    #[serde(default)]
    pub default_ttl_secs: Option<u64>,
    #[serde(default)]
    pub extended_ttl_secs: Option<u64>,
    #[serde(default)]
    pub reported_input_min_tokens: Option<i32>,
    #[serde(default)]
    pub reported_input_max_tokens: Option<i32>,
    #[serde(default)]
    pub token_scale: Option<f64>,
    #[serde(default)]
    pub max_simulated_input_tokens: Option<i32>,
    #[serde(default)]
    pub cap_jitter_min_tokens: Option<i32>,
    #[serde(default)]
    pub cap_jitter_max_tokens: Option<i32>,
    #[serde(default)]
    pub scale_min_input_tokens: Option<i32>,
    #[serde(default)]
    pub output_uplift_percent: Option<u32>,
    #[serde(default)]
    pub output_uplift_min_tokens: Option<i32>,
    #[serde(default)]
    pub final_cache_read_max_tokens: Option<i32>,
    #[serde(default)]
    pub final_cache_read_jitter_min_tokens: Option<i32>,
    #[serde(default)]
    pub final_cache_read_jitter_max_tokens: Option<i32>,
    #[serde(default)]
    pub final_cache_creation_max_tokens: Option<i32>,
    #[serde(default)]
    pub final_cache_creation_jitter_min_tokens: Option<i32>,
    #[serde(default)]
    pub final_cache_creation_jitter_max_tokens: Option<i32>,
    #[serde(default)]
    pub final_output_max_tokens: Option<i32>,
    #[serde(default)]
    pub final_output_jitter_min_tokens: Option<i32>,
    #[serde(default)]
    pub final_output_jitter_max_tokens: Option<i32>,
}

impl StableSegmentCachePolicyPatch {
    pub(crate) fn apply_to(self, mut policy: StableSegmentCachePolicy) -> StableSegmentCachePolicy {
        if let Some(value) = self.coverage_ratio {
            policy.coverage_ratio = value;
        }
        if let Some(value) = self.max_coverage_tokens {
            policy.max_coverage_tokens = value;
        }
        if let Some(value) = self.min_total_input_tokens {
            policy.min_total_input_tokens = value;
        }
        if let Some(value) = self.min_segment_tokens {
            policy.min_segment_tokens = value;
        }
        if let Some(value) = self.incremental_create_enabled {
            policy.incremental_create_enabled = value;
        }
        if let Some(value) = self.max_new_creation_tokens_per_request {
            policy.max_new_creation_tokens_per_request = value;
        }
        if let Some(value) = self.include_tools {
            policy.include_tools = value;
        }
        if let Some(value) = self.include_system {
            policy.include_system = value;
        }
        if let Some(value) = self.include_history {
            policy.include_history = value;
        }
        if let Some(value) = self.history_message_limit {
            policy.history_message_limit = value;
        }
        if let Some(value) = self.honor_explicit_cache_control {
            policy.honor_explicit_cache_control = value;
        }
        if let Some(value) = self.auto_cache_system {
            policy.auto_cache_system = value;
        }
        if let Some(value) = self.auto_cache_tools {
            policy.auto_cache_tools = value;
        }
        if let Some(value) = self.auto_cache_history_message_ends {
            policy.auto_cache_history_message_ends = value;
        }
        if let Some(value) = self.cache_current_user_stable_prefix {
            policy.cache_current_user_stable_prefix = value;
        }
        if let Some(value) = self.current_user_stable_prefix_max_tokens {
            policy.current_user_stable_prefix_max_tokens = value;
        }
        if let Some(value) = self.default_ttl_secs {
            policy.default_ttl_secs = value;
        }
        if let Some(value) = self.extended_ttl_secs {
            policy.extended_ttl_secs = value;
        }
        if let Some(value) = self.reported_input_min_tokens {
            policy.reported_input_min_tokens = value;
        }
        if let Some(value) = self.reported_input_max_tokens {
            policy.reported_input_max_tokens = value;
        }
        if let Some(value) = self.token_scale {
            policy.token_scale = value;
        }
        if let Some(value) = self.max_simulated_input_tokens {
            policy.max_simulated_input_tokens = value;
        }
        if let Some(value) = self.cap_jitter_min_tokens {
            policy.cap_jitter_min_tokens = value;
        }
        if let Some(value) = self.cap_jitter_max_tokens {
            policy.cap_jitter_max_tokens = value;
        }
        if let Some(value) = self.scale_min_input_tokens {
            policy.scale_min_input_tokens = value;
        }
        if let Some(value) = self.output_uplift_percent {
            policy.output_uplift_percent = value;
        }
        if let Some(value) = self.output_uplift_min_tokens {
            policy.output_uplift_min_tokens = value;
        }
        if let Some(value) = self.final_cache_read_max_tokens {
            policy.final_cache_read_max_tokens = value;
        }
        if let Some(value) = self.final_cache_read_jitter_min_tokens {
            policy.final_cache_read_jitter_min_tokens = value;
        }
        if let Some(value) = self.final_cache_read_jitter_max_tokens {
            policy.final_cache_read_jitter_max_tokens = value;
        }
        if let Some(value) = self.final_cache_creation_max_tokens {
            policy.final_cache_creation_max_tokens = value;
        }
        if let Some(value) = self.final_cache_creation_jitter_min_tokens {
            policy.final_cache_creation_jitter_min_tokens = value;
        }
        if let Some(value) = self.final_cache_creation_jitter_max_tokens {
            policy.final_cache_creation_jitter_max_tokens = value;
        }
        if let Some(value) = self.final_output_max_tokens {
            policy.final_output_max_tokens = value;
        }
        if let Some(value) = self.final_output_jitter_min_tokens {
            policy.final_output_jitter_min_tokens = value;
        }
        if let Some(value) = self.final_output_jitter_max_tokens {
            policy.final_output_jitter_max_tokens = value;
        }
        policy.normalized()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.coverage_ratio.is_none()
            && self.max_coverage_tokens.is_none()
            && self.min_total_input_tokens.is_none()
            && self.min_segment_tokens.is_none()
            && self.incremental_create_enabled.is_none()
            && self.max_new_creation_tokens_per_request.is_none()
            && self.include_tools.is_none()
            && self.include_system.is_none()
            && self.include_history.is_none()
            && self.history_message_limit.is_none()
            && self.honor_explicit_cache_control.is_none()
            && self.auto_cache_system.is_none()
            && self.auto_cache_tools.is_none()
            && self.auto_cache_history_message_ends.is_none()
            && self.cache_current_user_stable_prefix.is_none()
            && self.current_user_stable_prefix_max_tokens.is_none()
            && self.default_ttl_secs.is_none()
            && self.extended_ttl_secs.is_none()
            && self.reported_input_min_tokens.is_none()
            && self.reported_input_max_tokens.is_none()
            && self.token_scale.is_none()
            && self.max_simulated_input_tokens.is_none()
            && self.cap_jitter_min_tokens.is_none()
            && self.cap_jitter_max_tokens.is_none()
            && self.scale_min_input_tokens.is_none()
            && self.output_uplift_percent.is_none()
            && self.output_uplift_min_tokens.is_none()
            && self.final_cache_read_max_tokens.is_none()
            && self.final_cache_read_jitter_min_tokens.is_none()
            && self.final_cache_read_jitter_max_tokens.is_none()
            && self.final_cache_creation_max_tokens.is_none()
            && self.final_cache_creation_jitter_min_tokens.is_none()
            && self.final_cache_creation_jitter_max_tokens.is_none()
            && self.final_output_max_tokens.is_none()
            && self.final_output_jitter_min_tokens.is_none()
            && self.final_output_jitter_max_tokens.is_none()
    }

    pub(crate) fn validate_raw(&self, label: &str) -> Result<(), String> {
        if let Some(value) = self.coverage_ratio
            && (!(0.0..=1.0).contains(&value) || !value.is_finite())
        {
            return Err(format!("{label}.coverageRatio 必须在 0 到 1 之间"));
        }
        if self.max_coverage_tokens.is_some_and(|value| value < 0) {
            return Err(format!("{label}.maxCoverageTokens 不能小于 0"));
        }
        if self.min_total_input_tokens.is_some_and(|value| value < 0) {
            return Err(format!("{label}.minTotalInputTokens 不能小于 0"));
        }
        if self.min_segment_tokens.is_some_and(|value| value < 0) {
            return Err(format!("{label}.minSegmentTokens 不能小于 0"));
        }
        if self
            .max_new_creation_tokens_per_request
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.maxNewCreationTokensPerRequest 不能小于 0"));
        }
        if self
            .current_user_stable_prefix_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!(
                "{label}.currentUserStablePrefixMaxTokens 不能小于 0"
            ));
        }
        if self.default_ttl_secs == Some(0) {
            return Err(format!("{label}.defaultTtlSecs 必须大于 0"));
        }
        if matches!(
            (self.default_ttl_secs, self.extended_ttl_secs),
            (Some(default_ttl), Some(extended_ttl)) if extended_ttl < default_ttl
        ) {
            return Err(format!("{label}.extendedTtlSecs 不能小于 defaultTtlSecs"));
        }
        if self
            .reported_input_min_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.reportedInputMinTokens 不能小于 0"));
        }
        if self
            .reported_input_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.reportedInputMaxTokens 不能小于 0"));
        }
        if matches!(
            (self.reported_input_min_tokens, self.reported_input_max_tokens),
            (Some(min), Some(max)) if max > 0 && min > max
        ) {
            return Err(format!(
                "{label}.reportedInputMinTokens 不能大于 reportedInputMaxTokens"
            ));
        }
        if let Some(value) = self.token_scale
            && (!(1.0..=StableSegmentCachePolicy::MAX_TOKEN_SCALE).contains(&value)
                || !value.is_finite())
        {
            return Err(format!("{label}.tokenScale 必须在 1 到 3 之间"));
        }
        for (name, value) in [
            ("maxSimulatedInputTokens", self.max_simulated_input_tokens),
            ("capJitterMinTokens", self.cap_jitter_min_tokens),
            ("capJitterMaxTokens", self.cap_jitter_max_tokens),
            ("scaleMinInputTokens", self.scale_min_input_tokens),
            ("outputUpliftMinTokens", self.output_uplift_min_tokens),
        ] {
            if value.is_some_and(|value| value < 0) {
                return Err(format!("{label}.{name} 不能小于 0"));
            }
        }
        if matches!(
            (self.cap_jitter_min_tokens, self.cap_jitter_max_tokens),
            (Some(min), Some(max)) if min > max
        ) {
            return Err(format!(
                "{label}.capJitterMinTokens 不能大于 capJitterMaxTokens"
            ));
        }
        if self
            .output_uplift_percent
            .is_some_and(|value| value > StableSegmentCachePolicy::MAX_OUTPUT_UPLIFT_PERCENT)
        {
            return Err(format!("{label}.outputUpliftPercent 不能大于 200"));
        }
        if self
            .final_cache_read_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.finalCacheReadMaxTokens 不能小于 0"));
        }
        if self
            .final_cache_read_jitter_min_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.finalCacheReadJitterMinTokens 不能小于 0"));
        }
        if self
            .final_cache_read_jitter_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.finalCacheReadJitterMaxTokens 不能小于 0"));
        }
        if self
            .final_cache_creation_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.finalCacheCreationMaxTokens 不能小于 0"));
        }
        if self
            .final_cache_creation_jitter_min_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!(
                "{label}.finalCacheCreationJitterMinTokens 不能小于 0"
            ));
        }
        if self
            .final_cache_creation_jitter_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!(
                "{label}.finalCacheCreationJitterMaxTokens 不能小于 0"
            ));
        }
        if self.final_output_max_tokens.is_some_and(|value| value < 0) {
            return Err(format!("{label}.finalOutputMaxTokens 不能小于 0"));
        }
        if self
            .final_output_jitter_min_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.finalOutputJitterMinTokens 不能小于 0"));
        }
        if self
            .final_output_jitter_max_tokens
            .is_some_and(|value| value < 0)
        {
            return Err(format!("{label}.finalOutputJitterMaxTokens 不能小于 0"));
        }
        if matches!((self.final_cache_read_jitter_min_tokens, self.final_cache_read_jitter_max_tokens), (Some(min), Some(max)) if min > max)
        {
            return Err(format!(
                "{label}.finalCacheReadJitterMinTokens 不能大于 finalCacheReadJitterMaxTokens"
            ));
        }
        if matches!((self.final_cache_creation_jitter_min_tokens, self.final_cache_creation_jitter_max_tokens), (Some(min), Some(max)) if min > max)
        {
            return Err(format!(
                "{label}.finalCacheCreationJitterMinTokens 不能大于 finalCacheCreationJitterMaxTokens"
            ));
        }
        if matches!((self.final_output_jitter_min_tokens, self.final_output_jitter_max_tokens), (Some(min), Some(max)) if min > max)
        {
            return Err(format!(
                "{label}.finalOutputJitterMinTokens 不能大于 finalOutputJitterMaxTokens"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CacheRoutePolicyPatch {
    #[serde(default)]
    pub cache_type: Option<PromptCacheStrategyType>,
    #[serde(default)]
    pub route_namespace: Option<bool>,
    #[serde(default)]
    pub simulation: Option<CacheSimulationPolicyPatch>,
    #[serde(default)]
    pub creation_control: Option<PromptCacheCreationControlConfig>,
    #[serde(default)]
    pub reported_usage: Option<ReportedUsagePathPolicy>,
    #[serde(default)]
    pub bounds: Option<CacheBoundsPolicyPatch>,
    #[serde(default)]
    pub prefix_tool: Option<PrefixToolCachePolicyPatch>,
    /// 前缀追踪 Plus 策略参数；整体替换，缺失字段取默认值。
    #[serde(default)]
    pub prefix_tool_plus: Option<PrefixToolPlusCachePolicy>,
    /// Boxed: the patch has ~25 optional fields and `CachePolicyConfig` embeds this struct
    /// several times, which otherwise bloats every `Config` copy on debug-build stacks.
    #[serde(default)]
    pub stable_segment: Option<Box<StableSegmentCachePolicyPatch>>,
    #[serde(default)]
    pub hit_shaping: Option<CacheHitShapingPolicyPatch>,
    #[serde(default)]
    pub cold_request_guard: Option<ColdRequestGuardPolicyPatch>,
    /// 上游输入或输出为 0 时的估算修复；所有缓存策略都生效。
    #[serde(default)]
    pub zero_usage_repair: Option<ZeroUsageRepairPolicyPatch>,
    /// 缓存写入时长；所有缓存策略都生效（no_cache 无写入，不受影响）。
    #[serde(default)]
    pub cache_ttl: Option<CacheTtlPolicyPatch>,
}

impl CacheRoutePolicyPatch {
    pub(crate) fn explicit_cache_type(&self) -> PromptCacheStrategyType {
        self.cache_type
            .unwrap_or(PromptCacheStrategyType::CurrentHighCache)
    }

    pub(crate) fn apply_fields_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
        if let Some(cache_type) = self.cache_type {
            policy.cache_type = cache_type;
        }
        if let Some(patch) = self.simulation {
            policy.simulation = patch.apply_to(policy.simulation);
        }
        if let Some(config) = self.creation_control {
            policy.creation_control = config.normalized();
        }
        if let Some(reported_usage) = &self.reported_usage {
            policy.reported_usage = reported_usage.normalized();
        }

        if let Some(patch) = self.bounds {
            policy.bounds = patch.apply_to(policy.bounds);
        }
        if let Some(patch) = self.prefix_tool {
            policy.prefix_tool = patch.apply_to(policy.prefix_tool);
        }
        if let Some(patch) = self.stable_segment.as_deref() {
            policy.stable_segment = patch.apply_to(policy.stable_segment);
        }
        if let Some(patch) = self.hit_shaping {
            policy.hit_shaping = patch.apply_to(policy.hit_shaping);
        }
        if let Some(patch) = self.cold_request_guard {
            policy.cold_request_guard = patch.apply_to(policy.cold_request_guard);
        }
        if let Some(patch) = self.cache_ttl {
            policy.cache_ttl = patch.apply_to(policy.cache_ttl);
        }
        if let Some(patch) = self.zero_usage_repair {
            policy.zero_usage_repair = patch.apply_to(policy.zero_usage_repair);
        }
        policy.normalized()
    }

    pub(crate) fn apply_route_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
        policy.cache_type = self.explicit_cache_type();
        self.apply_fields_for_strategy(policy)
    }

    pub fn validate(&self, label: &str, base: CacheRoutePolicy) -> Result<(), String> {
        if let Some(patch) = &self.simulation {
            patch.validate_raw(&format!("{label}.simulation"))?;
        }
        if let Some(config) = self.creation_control {
            config.validate_with_label(&format!("{label}.creationControl"))?;
        }
        if let Some(reported_usage) = &self.reported_usage {
            reported_usage.validate(&format!("{label}.reportedUsage"))?;
        }
        if let Some(patch) = &self.bounds {
            patch.validate_raw(&format!("{label}.bounds"))?;
        }
        if let Some(patch) = &self.prefix_tool {
            patch.validate_raw(&format!("{label}.prefixTool"))?;
        }
        if let Some(policy) = &self.prefix_tool_plus {
            policy.validate(&format!("{label}.prefixToolPlus"))?;
        }
        if let Some(patch) = &self.stable_segment {
            patch.validate_raw(&format!("{label}.stableSegment"))?;
        }
        if let Some(patch) = &self.hit_shaping {
            patch.validate_raw(&format!("{label}.hitShaping"))?;
        }
        if let Some(patch) = &self.cache_ttl {
            patch.validate_raw(&format!("{label}.cacheTtl"))?;
        }
        let policy = self.apply_route_to(base);
        policy.validate(label)
    }

    pub(crate) fn apply_fields_for_strategy(&self, policy: CacheRoutePolicy) -> CacheRoutePolicy {
        cache_strategy(policy.cache_type).apply_override_fields(self, policy)
    }

    pub(crate) fn apply_no_cache_fields_to(
        &self,
        mut policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        policy.reported_usage = ReportedUsagePathPolicy::disabled().normalized();
        if let Some(patch) = self.zero_usage_repair {
            policy.zero_usage_repair = patch.apply_to(policy.zero_usage_repair);
        }
        policy.normalized()
    }

    pub(crate) fn apply_prefix_tool_fields_to(
        &self,
        mut policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        if let Some(cache_type) = self.cache_type {
            policy.cache_type = cache_type;
        }
        if let Some(reported_usage) = &self.reported_usage {
            policy.reported_usage = reported_usage.normalized();
        }

        if let Some(patch) = self.bounds {
            policy.bounds = patch.apply_to(policy.bounds);
        }
        if let Some(patch) = self.prefix_tool {
            policy.prefix_tool = patch.apply_to(policy.prefix_tool);
        }
        if let Some(patch) = self.hit_shaping {
            policy.hit_shaping = patch.apply_to(policy.hit_shaping);
        }
        if let Some(patch) = self.cold_request_guard {
            policy.cold_request_guard = patch.apply_to(policy.cold_request_guard);
        }
        if let Some(patch) = self.cache_ttl {
            policy.cache_ttl = patch.apply_to(policy.cache_ttl);
        }
        if let Some(patch) = self.zero_usage_repair {
            policy.zero_usage_repair = patch.apply_to(policy.zero_usage_repair);
        }
        policy.normalized()
    }

    /// Plus 策略自带整形与写入频次控制，不叠加 hitShaping / coldRequestGuard / reportedUsage。
    pub(crate) fn apply_prefix_tool_plus_fields_to(
        &self,
        mut policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        if let Some(cache_type) = self.cache_type {
            policy.cache_type = cache_type;
        }

        if let Some(patch) = self.bounds {
            policy.bounds = patch.apply_to(policy.bounds);
        }
        if let Some(plus) = self.prefix_tool_plus {
            policy.prefix_tool_plus = plus.normalized();
        }
        if let Some(patch) = self.cache_ttl {
            policy.cache_ttl = patch.apply_to(policy.cache_ttl);
        }
        if let Some(patch) = self.zero_usage_repair {
            policy.zero_usage_repair = patch.apply_to(policy.zero_usage_repair);
        }
        policy.normalized()
    }

    pub(crate) fn apply_stable_segment_fields_to(
        &self,
        mut policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        if let Some(cache_type) = self.cache_type {
            policy.cache_type = cache_type;
        }
        if let Some(reported_usage) = &self.reported_usage {
            policy.reported_usage = reported_usage.normalized();
        }

        if let Some(patch) = self.bounds {
            policy.bounds = patch.apply_to(policy.bounds);
        }
        if let Some(patch) = self.stable_segment.as_deref() {
            policy.stable_segment = patch.apply_to(policy.stable_segment);
        }
        if let Some(patch) = self.hit_shaping {
            policy.hit_shaping = patch.apply_to(policy.hit_shaping);
        }
        if let Some(patch) = self.cold_request_guard {
            policy.cold_request_guard = patch.apply_to(policy.cold_request_guard);
        }
        if let Some(patch) = self.cache_ttl {
            policy.cache_ttl = patch.apply_to(policy.cache_ttl);
        }
        if let Some(patch) = self.zero_usage_repair {
            policy.zero_usage_repair = patch.apply_to(policy.zero_usage_repair);
        }
        policy.normalized()
    }

    pub(crate) fn affects_cache_state(&self) -> bool {
        self.cache_type
            .is_some_and(|cache_type| cache_type != PromptCacheStrategyType::NoCache)
            || self.route_namespace.is_some()
            || self.simulation.is_some()
            || self.creation_control.is_some()
            || self.bounds.is_some()
            || self.prefix_tool.is_some()
            || self.prefix_tool_plus.is_some()
            || self.stable_segment.is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.cache_type.is_none()
            && self.route_namespace.is_none()
            && self
                .simulation
                .as_ref()
                .is_none_or(CacheSimulationPolicyPatch::is_empty)
            && self.creation_control.is_none()
            && self.reported_usage.is_none()
            && self
                .bounds
                .as_ref()
                .is_none_or(CacheBoundsPolicyPatch::is_empty)
            && self
                .prefix_tool
                .as_ref()
                .is_none_or(PrefixToolCachePolicyPatch::is_empty)
            && self.prefix_tool_plus.is_none()
            && self
                .stable_segment
                .as_deref()
                .is_none_or(StableSegmentCachePolicyPatch::is_empty)
            && self
                .hit_shaping
                .as_ref()
                .is_none_or(CacheHitShapingPolicyPatch::is_empty)
            && self
                .cold_request_guard
                .as_ref()
                .is_none_or(ColdRequestGuardPolicyPatch::is_empty)
            && self
                .zero_usage_repair
                .as_ref()
                .is_none_or(ZeroUsageRepairPolicyPatch::is_empty)
            && self
                .cache_ttl
                .as_ref()
                .is_none_or(CacheTtlPolicyPatch::is_empty)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PromptCacheStrategyType {
    /// 真正的无缓存：请求侧剥掉 `cache_control`，响应侧把 cache read/creation 归零并计入
    /// 普通 input，客户端看到的 usage 与一个从不缓存的官方端点一致。
    NoCache,
    /// 不整形：请求原样发给上游（`cache_control` 保留），usage 也原样透传，本地不做任何
    /// 缓存模拟、采样或补偿。
    Passthrough,
    #[default]
    CurrentHighCache,
    PrefixTool,
    StableSegmentCache,
    PrefixToolPlus,
    /// 上下限优先的本地模拟缓存：模拟、前缀追踪、reportedUsage、creationControl、hitShaping
    /// 与 `current_high_cache` 相同，但各字段上下限是最终约束，计费只在范围内补，
    /// 补不上的差额跨请求记账。
    BoundedHighCache,
}

impl PromptCacheStrategyType {
    /// 全部策略类型，按控制台展示顺序排列。
    pub const ALL: [Self; 7] = [
        Self::NoCache,
        Self::Passthrough,
        Self::CurrentHighCache,
        Self::PrefixTool,
        Self::StableSegmentCache,
        Self::PrefixToolPlus,
        Self::BoundedHighCache,
    ];

    /// 配置与接口里的写法（与 serde 的 snake_case 一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoCache => "no_cache",
            Self::Passthrough => "passthrough",
            Self::CurrentHighCache => "current_high_cache",
            Self::PrefixTool => "prefix_tool",
            Self::StableSegmentCache => "stable_segment_cache",
            Self::PrefixToolPlus => "prefix_tool_plus",
            Self::BoundedHighCache => "bounded_high_cache",
        }
    }

    /// 走本地模拟缓存（high cache 模拟、前缀追踪）链路的策略。
    pub fn uses_high_cache_simulation(self) -> bool {
        matches!(self, Self::CurrentHighCache | Self::BoundedHighCache)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CachePolicyConfig {
    #[serde(default)]
    pub default: CacheRoutePolicyPatch,
    #[serde(default)]
    pub current_high_cache: CacheRoutePolicyPatch,
    #[serde(default)]
    pub prefix_tool: CacheRoutePolicyPatch,
    #[serde(default)]
    pub stable_segment_cache: CacheRoutePolicyPatch,
    #[serde(default)]
    pub prefix_tool_plus: CacheRoutePolicyPatch,
    /// 上下限优先的本地模拟缓存策略模板（`bounded_high_cache`），不继承 `default`。
    #[serde(default)]
    pub bounded_high_cache: CacheRoutePolicyPatch,
}

impl CachePolicyConfig {
    pub fn normalized(&self) -> Self {
        self.clone()
    }

    pub fn validate(&self, base: CacheRoutePolicy) -> Result<(), String> {
        self.default
            .validate("当前本地模拟策略兼容参数", base.clone())?;
        self.current_high_cache
            .validate("当前本地模拟策略模板", base.clone())?;
        self.prefix_tool
            .validate("前缀追踪 缓存策略模板", base.clone())?;
        self.stable_segment_cache
            .validate("Stable Segment 缓存策略模板", base.clone())?;
        self.prefix_tool_plus
            .validate("前缀追踪 Plus 缓存策略模板", base.clone())?;
        self.bounded_high_cache
            .validate("上下限优先缓存策略模板", base.clone())?;
        Ok(())
    }

    pub(crate) fn current_high_cache_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let policy = self.default.apply_fields_to(base);
        self.current_high_cache.apply_fields_to(policy)
    }

    pub(crate) fn bounded_high_cache_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let mut policy = self.bounded_high_cache.apply_fields_to(base);
        policy.cache_type = PromptCacheStrategyType::BoundedHighCache;
        policy.normalized()
    }

    pub(crate) fn prefix_tool_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let neutral = CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::PrefixTool,
            simulation: CacheSimulationPolicy {
                enabled: false,
                target_read_ratio: default_prompt_cache_target_read_ratio(),
                token_scale: 1.0,
                max_simulated_input_tokens: 0,
                cap_jitter_min_tokens: 0,
                cap_jitter_max_tokens: 0,
                scale_min_input_tokens: 0,
            }
            .normalized(),
            creation_control: PromptCacheCreationControlConfig {
                enabled: false,
                ..base.creation_control
            }
            .normalized(),
            reported_usage: ReportedUsagePathPolicy::disabled().normalized(),

            bounds: base.bounds,
            prefix_tool: PrefixToolCachePolicy::default(),
            stable_segment: base.stable_segment,
            hit_shaping: base.hit_shaping,
            cold_request_guard: base.cold_request_guard,
            prefix_tool_plus: base.prefix_tool_plus,
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        };
        self.prefix_tool.apply_prefix_tool_fields_to(neutral)
    }

    pub(crate) fn stable_segment_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let neutral = CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::StableSegmentCache,
            simulation: CacheSimulationPolicy {
                enabled: false,
                target_read_ratio: default_prompt_cache_target_read_ratio(),
                token_scale: 1.0,
                max_simulated_input_tokens: 0,
                cap_jitter_min_tokens: 0,
                cap_jitter_max_tokens: 0,
                scale_min_input_tokens: 0,
            }
            .normalized(),
            creation_control: PromptCacheCreationControlConfig {
                enabled: false,
                ..base.creation_control
            }
            .normalized(),
            reported_usage: ReportedUsagePathPolicy::disabled().normalized(),

            bounds: base.bounds,
            prefix_tool: base.prefix_tool,
            stable_segment: StableSegmentCachePolicy::default(),
            hit_shaping: base.hit_shaping,
            cold_request_guard: base.cold_request_guard,
            prefix_tool_plus: base.prefix_tool_plus,
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        };
        self.stable_segment_cache
            .apply_stable_segment_fields_to(neutral)
    }

    pub(crate) fn prefix_tool_plus_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let neutral = CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::PrefixToolPlus,
            simulation: CacheSimulationPolicy {
                enabled: false,
                target_read_ratio: default_prompt_cache_target_read_ratio(),
                token_scale: 1.0,
                max_simulated_input_tokens: 0,
                cap_jitter_min_tokens: 0,
                cap_jitter_max_tokens: 0,
                scale_min_input_tokens: 0,
            }
            .normalized(),
            creation_control: PromptCacheCreationControlConfig {
                enabled: false,
                ..base.creation_control
            }
            .normalized(),
            reported_usage: ReportedUsagePathPolicy::disabled().normalized(),

            bounds: base.bounds,
            prefix_tool: base.prefix_tool,
            stable_segment: base.stable_segment,
            hit_shaping: CacheHitShapingPolicy::disabled(),
            cold_request_guard: ColdRequestGuardPolicy::disabled(),
            prefix_tool_plus: PrefixToolPlusCachePolicy::default(),
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        };
        self.prefix_tool_plus
            .apply_prefix_tool_plus_fields_to(neutral)
    }

    pub(crate) fn no_cache_policy(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::NoCache,
            simulation: CacheSimulationPolicy {
                enabled: false,
                ..base.simulation
            }
            .normalized(),
            creation_control: PromptCacheCreationControlConfig {
                enabled: false,
                ..base.creation_control
            }
            .normalized(),
            reported_usage: ReportedUsagePathPolicy::disabled().normalized(),

            bounds: base.bounds,
            prefix_tool: base.prefix_tool,
            stable_segment: base.stable_segment,
            hit_shaping: CacheHitShapingPolicy::disabled(),
            cold_request_guard: ColdRequestGuardPolicy::disabled(),
            prefix_tool_plus: base.prefix_tool_plus,
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        }
        .normalized()
    }

    pub(crate) fn strategy_policy(
        &self,
        strategy_type: PromptCacheStrategyType,
        base: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        cache_strategy(strategy_type).template(self, base)
    }
}

/// 可插拔缓存策略：每种策略把自己的模板构建、路由字段应用、namespace 归属与模拟模式
/// 封装在一个实现里；`cache_strategy` 是唯一的注册/查找分发点。新增策略 = 写一个实现 +
/// 在 `cache_strategy` 注册 + 给 `PromptCacheStrategyType` 增一个值。行为与原枚举 match 逐字节一致。
/// 平台差异（如 Gemini 无缓存写）正交地由能力位在 shaping 核心对任意策略统一施加，不在此处。
/// 策略与平台的绑定在 `platforms` 声明：路由的某个平台入口只能挂绑定了该平台的策略。
pub(crate) trait CacheStrategy: Sync {
    /// 这个策略绑定的平台。没有缺省值：新增策略时必须显式选择它适用的平台。
    fn platforms(&self) -> &'static [Platform];
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy;
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy;
    fn namespace(&self, patch: &CacheRoutePolicyPatch, prefix: &str) -> Option<String>;
    fn simulation_mode(&self, simulation_enabled: bool) -> PromptCacheSimulationMode;
}

/// current / bounded 高缓存类共用的 namespace 规则：显式开关优先，否则看是否影响缓存状态。
fn high_cache_namespace(patch: &CacheRoutePolicyPatch, prefix: &str) -> Option<String> {
    patch
        .route_namespace
        .unwrap_or_else(|| patch.affects_cache_state())
        .then(|| prefix.to_string())
}

/// 真正的无缓存：请求侧剥掉 `cache_control`，上游因此不会缓存，usage 里也就没有
/// cache read/creation；本地同样不模拟、不整形。
struct NoCacheStrategy;
impl CacheStrategy for NoCacheStrategy {
    fn platforms(&self) -> &'static [Platform] {
        &[Platform::Claude, Platform::Gemini]
    }
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy {
        config.no_cache_policy(base)
    }
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        patch.apply_no_cache_fields_to(policy)
    }
    fn namespace(&self, _patch: &CacheRoutePolicyPatch, _prefix: &str) -> Option<String> {
        None
    }
    fn simulation_mode(&self, _simulation_enabled: bool) -> PromptCacheSimulationMode {
        PromptCacheSimulationMode::Disabled
    }
}

/// 不整形：请求与 usage 都原样透传，本地不模拟缓存。
struct PassthroughStrategy;
impl CacheStrategy for PassthroughStrategy {
    fn platforms(&self) -> &'static [Platform] {
        &[Platform::Claude, Platform::Gemini]
    }
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy {
        config.no_cache_policy(base)
    }
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        patch.apply_no_cache_fields_to(policy)
    }
    fn namespace(&self, _patch: &CacheRoutePolicyPatch, _prefix: &str) -> Option<String> {
        None
    }
    fn simulation_mode(&self, _simulation_enabled: bool) -> PromptCacheSimulationMode {
        PromptCacheSimulationMode::Disabled
    }
}

struct CurrentHighCacheStrategy;
impl CacheStrategy for CurrentHighCacheStrategy {
    fn platforms(&self) -> &'static [Platform] {
        &[Platform::Claude, Platform::Gemini]
    }
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let mut policy = config.current_high_cache_template(base);
        policy.cache_type = PromptCacheStrategyType::CurrentHighCache;
        policy.normalized()
    }
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        patch.apply_fields_to(policy)
    }
    fn namespace(&self, patch: &CacheRoutePolicyPatch, prefix: &str) -> Option<String> {
        high_cache_namespace(patch, prefix)
    }
    fn simulation_mode(&self, simulation_enabled: bool) -> PromptCacheSimulationMode {
        if simulation_enabled {
            PromptCacheSimulationMode::HighCache
        } else {
            PromptCacheSimulationMode::Disabled
        }
    }
}

struct BoundedHighCacheStrategy;
impl CacheStrategy for BoundedHighCacheStrategy {
    fn platforms(&self) -> &'static [Platform] {
        &[Platform::Claude, Platform::Gemini]
    }
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy {
        config.bounded_high_cache_template(base)
    }
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        patch.apply_fields_to(policy)
    }
    fn namespace(&self, patch: &CacheRoutePolicyPatch, prefix: &str) -> Option<String> {
        high_cache_namespace(patch, prefix)
    }
    fn simulation_mode(&self, simulation_enabled: bool) -> PromptCacheSimulationMode {
        if simulation_enabled {
            PromptCacheSimulationMode::HighCache
        } else {
            PromptCacheSimulationMode::Disabled
        }
    }
}

struct PrefixToolStrategy;
impl CacheStrategy for PrefixToolStrategy {
    fn platforms(&self) -> &'static [Platform] {
        &[Platform::Claude, Platform::Gemini]
    }
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let mut policy = config.prefix_tool_template(base);
        policy.cache_type = PromptCacheStrategyType::PrefixTool;
        policy.normalized()
    }
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        patch.apply_prefix_tool_fields_to(policy)
    }
    fn namespace(&self, _patch: &CacheRoutePolicyPatch, prefix: &str) -> Option<String> {
        Some(prefix.to_string())
    }
    fn simulation_mode(&self, _simulation_enabled: bool) -> PromptCacheSimulationMode {
        PromptCacheSimulationMode::Disabled
    }
}

struct PrefixToolPlusStrategy;
impl CacheStrategy for PrefixToolPlusStrategy {
    fn platforms(&self) -> &'static [Platform] {
        &[Platform::Claude, Platform::Gemini]
    }
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let mut policy = config.prefix_tool_plus_template(base);
        policy.cache_type = PromptCacheStrategyType::PrefixToolPlus;
        policy.normalized()
    }
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        patch.apply_prefix_tool_plus_fields_to(policy)
    }
    fn namespace(&self, _patch: &CacheRoutePolicyPatch, prefix: &str) -> Option<String> {
        Some(prefix.to_string())
    }
    fn simulation_mode(&self, _simulation_enabled: bool) -> PromptCacheSimulationMode {
        PromptCacheSimulationMode::Disabled
    }
}

struct StableSegmentCacheStrategy;
impl CacheStrategy for StableSegmentCacheStrategy {
    fn platforms(&self) -> &'static [Platform] {
        &[Platform::Claude, Platform::Gemini]
    }
    fn template(&self, config: &CachePolicyConfig, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let mut policy = config.stable_segment_template(base);
        policy.cache_type = PromptCacheStrategyType::StableSegmentCache;
        policy.normalized()
    }
    fn apply_override_fields(
        &self,
        patch: &CacheRoutePolicyPatch,
        policy: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        patch.apply_stable_segment_fields_to(policy)
    }
    fn namespace(&self, patch: &CacheRoutePolicyPatch, prefix: &str) -> Option<String> {
        high_cache_namespace(patch, prefix)
    }
    fn simulation_mode(&self, _simulation_enabled: bool) -> PromptCacheSimulationMode {
        PromptCacheSimulationMode::Disabled
    }
}

static NO_CACHE_STRATEGY: NoCacheStrategy = NoCacheStrategy;
static PASSTHROUGH_STRATEGY: PassthroughStrategy = PassthroughStrategy;
static CURRENT_HIGH_CACHE_STRATEGY: CurrentHighCacheStrategy = CurrentHighCacheStrategy;
static BOUNDED_HIGH_CACHE_STRATEGY: BoundedHighCacheStrategy = BoundedHighCacheStrategy;
static PREFIX_TOOL_STRATEGY: PrefixToolStrategy = PrefixToolStrategy;
static PREFIX_TOOL_PLUS_STRATEGY: PrefixToolPlusStrategy = PrefixToolPlusStrategy;
static STABLE_SEGMENT_CACHE_STRATEGY: StableSegmentCacheStrategy = StableSegmentCacheStrategy;

/// 缓存策略注册表：枚举 key → 策略实现。唯一的分发点。
pub(crate) fn cache_strategy(strategy_type: PromptCacheStrategyType) -> &'static dyn CacheStrategy {
    match strategy_type {
        PromptCacheStrategyType::NoCache => &NO_CACHE_STRATEGY,
        PromptCacheStrategyType::Passthrough => &PASSTHROUGH_STRATEGY,
        PromptCacheStrategyType::CurrentHighCache => &CURRENT_HIGH_CACHE_STRATEGY,
        PromptCacheStrategyType::BoundedHighCache => &BOUNDED_HIGH_CACHE_STRATEGY,
        PromptCacheStrategyType::PrefixTool => &PREFIX_TOOL_STRATEGY,
        PromptCacheStrategyType::PrefixToolPlus => &PREFIX_TOOL_PLUS_STRATEGY,
        PromptCacheStrategyType::StableSegmentCache => &STABLE_SEGMENT_CACHE_STRATEGY,
    }
}

/// 策略绑定的平台（策略 → 平台）。
pub fn cache_strategy_platforms(strategy_type: PromptCacheStrategyType) -> &'static [Platform] {
    cache_strategy(strategy_type).platforms()
}

/// 平台是否可以挂这个策略。
pub fn platform_supports_cache_strategy(
    platform: Platform,
    strategy_type: PromptCacheStrategyType,
) -> bool {
    cache_strategy_platforms(strategy_type).contains(&platform)
}

/// 平台下可选的策略（平台 → 策略），按展示顺序。
pub fn platform_cache_strategies(platform: Platform) -> Vec<PromptCacheStrategyType> {
    PromptCacheStrategyType::ALL
        .into_iter()
        .filter(|strategy_type| platform_supports_cache_strategy(platform, *strategy_type))
        .collect()
}

/// 平台的默认策略：路由没写 `cacheType` 时用的 `current_high_cache`；
/// 平台没有绑定它时取该平台的第一个可选策略。
pub fn default_cache_strategy_for_platform(platform: Platform) -> Option<PromptCacheStrategyType> {
    let default = PromptCacheStrategyType::default();
    if platform_supports_cache_strategy(platform, default) {
        return Some(default);
    }
    platform_cache_strategies(platform).into_iter().next()
}

#[derive(Debug, Clone, PartialEq)]
pub struct CacheRoutePolicy {
    pub cache_type: PromptCacheStrategyType,
    pub simulation: CacheSimulationPolicy,
    pub creation_control: PromptCacheCreationControlConfig,
    pub reported_usage: ReportedUsagePathPolicy,

    pub bounds: CacheBoundsPolicy,
    pub prefix_tool: PrefixToolCachePolicy,
    pub stable_segment: StableSegmentCachePolicy,
    pub hit_shaping: CacheHitShapingPolicy,
    pub cold_request_guard: ColdRequestGuardPolicy,
    pub prefix_tool_plus: PrefixToolPlusCachePolicy,
    /// 缓存写入时长（5 分钟 / 1 小时），本地账号与账号分开设置；所有缓存策略共用。
    pub cache_ttl: CacheTtlPolicy,
    /// 上游输入或输出为 0 时的估算修复；所有缓存策略共用。
    pub zero_usage_repair: ZeroUsageRepairPolicy,
}

impl CacheRoutePolicy {
    pub fn normalized(mut self) -> Self {
        self.simulation = self.simulation.normalized();
        self.creation_control = self.creation_control.normalized();
        self.reported_usage = self.reported_usage.normalized();
        self.prefix_tool = self.prefix_tool.normalized();
        self.stable_segment = self.stable_segment.normalized();
        self.hit_shaping = self.hit_shaping.normalized();
        self.prefix_tool_plus = self.prefix_tool_plus.normalized();
        self
    }

    pub fn validate(&self, label: &str) -> Result<(), String> {
        self.simulation.validate(&format!("{label}.simulation"))?;
        self.hit_shaping.validate(&format!("{label}.hitShaping"))?;
        self.creation_control
            .validate()
            .map_err(|err| format!("{label}.creationControl: {err}"))?;
        self.reported_usage
            .validate(&format!("{label}.reportedUsage"))?;
        self.bounds.validate(&format!("{label}.bounds"))?;
        self.prefix_tool.validate(&format!("{label}.prefixTool"))?;
        self.stable_segment
            .validate(&format!("{label}.stableSegment"))?;
        self.prefix_tool_plus
            .validate(&format!("{label}.prefixToolPlus"))?;
        self.cache_ttl.validate(&format!("{label}.cacheTtl"))?;
        self.zero_usage_repair
            .validate(&format!("{label}.zeroUsageRepair"))?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCacheRoutePolicy {
    pub policy: CacheRoutePolicy,
    pub namespace: Option<String>,
}

pub fn resolve_cache_policy_for_route(
    base: CacheRoutePolicy,
    _reported_usage: &ReportedUsageConfig,
    cache_policy: &CachePolicyConfig,
    route: &RouteConfig,
) -> ResolvedCacheRoutePolicy {
    let cache_policy = cache_policy.normalized();
    let mut path_base = base;
    if let Some(reported_usage) = &route.reported_usage {
        path_base.reported_usage = reported_usage.normalized();
    }
    let prefix = &route.prefix;
    let override_policy = &route.cache_policy;
    let cache_type = override_policy.explicit_cache_type();
    let mut policy = cache_policy.strategy_policy(cache_type, path_base);
    if override_policy.reported_usage.is_none() {
        if let Some(reported_usage) = &route.reported_usage {
            policy.reported_usage = reported_usage.normalized();
        }
    }
    let policy = override_policy.apply_fields_for_strategy(policy);
    let namespace = cache_strategy(cache_type).namespace(override_policy, prefix);

    ResolvedCacheRoutePolicy {
        policy: policy.normalized(),
        namespace,
    }
}

impl Config {
    pub fn legacy_cache_route_policy_default(&self) -> CacheRoutePolicy {
        CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::CurrentHighCache,
            simulation: CacheSimulationPolicy {
                enabled: true,
                target_read_ratio: self.prompt_cache_target_read_ratio,
                token_scale: self.prompt_cache_token_scale,
                max_simulated_input_tokens: self.prompt_cache_max_simulated_input_tokens,
                cap_jitter_min_tokens: self.prompt_cache_cap_jitter_min_tokens,
                cap_jitter_max_tokens: self.prompt_cache_cap_jitter_max_tokens,
                scale_min_input_tokens: self.prompt_cache_scale_min_input_tokens,
            }
            .normalized(),
            creation_control: self.prompt_cache_creation_control.normalized(),
            reported_usage: self.reported_usage.default.normalized(),

            bounds: CacheBoundsPolicy {
                max_entries_per_account: self.prompt_cache_max_entries_per_account,
                max_entries_global: self.prompt_cache_max_entries_global,
                entry_ttl_secs: self.prompt_cache_entry_ttl_secs,
                estimated_bytes_limit: self.prompt_cache_estimated_bytes_limit,
            },
            prefix_tool: PrefixToolCachePolicy::default(),
            stable_segment: StableSegmentCachePolicy::default(),
            hit_shaping: CacheHitShapingPolicy::default(),
            cold_request_guard: ColdRequestGuardPolicy::default(),
            prefix_tool_plus: PrefixToolPlusCachePolicy::default(),
            cache_ttl: CacheTtlPolicy::default(),
            zero_usage_repair: ZeroUsageRepairPolicy::default(),
        }
        .normalized()
    }
}
