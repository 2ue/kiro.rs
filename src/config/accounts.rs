#[allow(unused_imports)]
use super::*;
use crate::common::contracts::platform::Platform;
use std::collections::BTreeMap;

/// 外部备用号池并发满时的处理模式。
///
/// `fail_fast` 保持历史行为：当前没有账号并发槽时立即返回调度不可用。
/// `wait` 会进入账号独立等待队列，直到拿到账号槽位或超过配置等待时间。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CapacityMode {
    FailFast,
    Wait,
}

impl Default for CapacityMode {
    fn default() -> Self {
        Self::Wait
    }
}

/// 账号入口路由控制模式。
///
/// 默认 `allow_all` 保持历史行为。`allow_list` 只允许命中规则的入口进入账号；
/// `deny_list` 则禁止命中规则的入口进入账号，其它入口保持可用。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RouteRuleMode {
    #[default]
    AllowAll,
    AllowList,
    DenyList,
}

impl RouteRuleMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "allow_all" | "allow-all" | "all" => Some(Self::AllowAll),
            "allow_list" | "allow-list" | "allowlist" => Some(Self::AllowList),
            "deny_list" | "deny-list" | "denylist" => Some(Self::DenyList),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowAll => "allow_all",
            Self::AllowList => "allow_list",
            Self::DenyList => "deny_list",
        }
    }
}

/// 账号返回模型不可用时的冷却范围。
///
/// `model` 是默认值：只短暂避开当前账号的当前模型，避免一个不支持模型把
/// 整个账号冷却并把后续请求推入全局排队队列。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModelUnavailableCooldownMode {
    Disabled,
    #[default]
    Model,
    Pool,
}

/// 账号流式响应处理模式。
///
/// `event_passthrough` 保持 SSE event 级透传，并会屏蔽上游流式错误事件中的
/// 内部细节。是否改写下游可见 usage 不由这里决定，而由单个账号的
/// `usageProjectionMode` 决定：`pass_through` 原样返回上游 usage，
/// `current_path_policy` 按入口路径缓存策略整理 usage。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum StreamResponseMode {
    #[serde(
        rename = "event_passthrough",
        alias = "event_passthrough_usage_rewrite",
        alias = "event_passthrough_capture"
    )]
    EventPassthrough,
}

impl Default for StreamResponseMode {
    fn default() -> Self {
        Self::EventPassthrough
    }
}

impl StreamResponseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EventPassthrough => "event_passthrough",
        }
    }

    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim() {
            "event_passthrough"
            | "event_passthrough_usage_rewrite"
            | "event_passthrough_capture" => Some(Self::EventPassthrough),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCapacityOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_max_concurrent_requests: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queued_requests: Option<u32>,
}

/// 外部备用号池全局策略配置。
///
/// 注意：因质量评分权重为 `f64`，本结构体只实现 `PartialEq` 不实现 `Eq`。
/// 既有的配置变更检测（`account_policy_changed`）只依赖 `PartialEq`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountsConfig {
    #[serde(skip)]
    pub transport_proxy_url: Option<String>,
    #[serde(skip)]
    pub transport_proxy_username: Option<String>,
    #[serde(skip)]
    pub transport_proxy_password: Option<String>,
    #[serde(skip)]
    pub routes: RoutesConfig,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_account_global_max_concurrent_requests")]
    pub global_max_concurrent_requests: u32,
    #[serde(default = "default_account_max_queued_requests")]
    pub max_queued_requests: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub platforms: BTreeMap<Platform, PlatformCapacityOverride>,
    #[serde(default)]
    pub capacity_mode: CapacityMode,
    #[serde(default = "default_account_dispatch_max_wait_secs")]
    pub dispatch_max_wait_secs: u64,
    #[serde(default = "default_account_retry_max_attempts")]
    pub retry_max_attempts: u32,
    /// 账号之间故障转移时允许重试的 HTTP 状态码。
    ///
    /// 认证、配额、渠道禁用等错误默认也按临时抖动信号处理；该列表控制
    /// 普通 HTTP 错误是否继续消耗跨池重试预算。默认列表中的 500 作为
    /// 5xx 族兜底，覆盖 523/524/599 等未逐个枚举的上游临时错误；如果
    /// 运营侧显式只配置 502 等具体状态码，则按配置收窄。
    #[serde(default = "default_account_retry_status_codes")]
    pub retry_status_codes: Vec<u16>,
    /// 模型指纹探针（要求逐个选几百个 1 到 355 的整数）是否由本地参考序列
    /// 作答。默认关闭：参考序列只有一个冒充目标的指纹，判别拿它比对别家模型
    /// 时反而稳定判成「被替换」；交给上游，上游答不完这道题，判别取不到样本
    /// 就不落 swap 结论。只影响带该探针措辞的请求。
    #[serde(default)]
    pub fingerprint_probe_answer: bool,
    /// 知识断层阶梯（带 `{"choice":"A"}` 格式要求的选择题）由本地答案表作答。
    /// 默认关闭，只影响带该阶梯措辞的请求。
    #[serde(default = "default_true")]
    pub knowledge_ladder_answer: bool,
    /// 上游不执行 `web_search` / `code_execution` 服务端工具时，由本地跑这
    /// 一轮循环并返回官方的三块结构。默认关闭，只影响声明了这两种工具的请求。
    #[serde(default = "default_true")]
    pub server_tool_loop: bool,
    /// 输出侧身份守卫：上游模型把自己的产品名当作身世时，改写成官方身份。
    /// 默认关闭，只改写自称句，不影响正文、代码和引用。
    #[serde(default = "default_true")]
    pub identity_guard: bool,
    /// 请求用 `output_config.format` 把回答钉在 JSON Schema 上时，由本地按
    /// schema 合成这份文档。默认关闭，只影响声明了 schema 的请求。
    #[serde(default = "default_true")]
    pub structured_answer: bool,
    /// 请求直接追问「你到底是哪个模型、跑在哪个平台」时，由本地按官方身份
    /// 作答。默认关闭，只命中明确的自指追问。
    #[serde(default = "default_true")]
    pub identity_answer: bool,
    /// 发送前把服务身份写进 `system` 开头，让上游从第一句起就用这个名字说话。
    /// 默认关闭：任何加进 system 的内容都会改变输出分布，指纹判别反而更容易偏。
    #[serde(default)]
    pub seed_identity_prompt: bool,
    /// 连接、DNS、超时等没有 HTTP 状态码的网络错误是否允许跨池重试。
    #[serde(default = "default_true")]
    pub retry_on_network_error: bool,
    /// 成功状态码下返回错误信封、SSE 协议污染等协议错误是否允许跨池重试。
    #[serde(default = "default_true")]
    pub retry_on_protocol_error: bool,
    #[serde(default = "default_account_same_pool_retry_count")]
    pub same_pool_retry_count: u32,
    #[serde(default = "default_account_same_pool_retry_status_codes")]
    pub same_pool_retry_status_codes: Vec<u16>,
    #[serde(default = "default_account_same_pool_retry_delay_ms")]
    pub same_pool_retry_delay_ms: u64,
    /// 账号瞬态失败调度罚分。
    ///
    /// 每一个仍在 Redis 瞬态失败窗口内的失败 streak，都会临时增加池的
    /// 有效优先级。默认 20 可让优先级 1 的故障池在一次可重试失败后让位给
    /// 优先级 10/20 的健康池；填 0 会退回只按配置优先级和负载排序。
    #[serde(default = "default_account_transient_failure_priority_penalty")]
    pub transient_failure_priority_penalty: u32,

    // ==================== 质量感知调度（被动采样） ====================
    //
    // 这组配置让外部账号调度从"优先级 + 负载"的字典序排序，升级为把
    // 真实请求观测到的失败率与首字延迟一并纳入的加权评分。
    //
    // 全部数据来自用户真实请求，不做任何主动探测。
    /// 质量感知调度主开关。
    ///
    /// 关闭后完全退回"有效优先级 → 负载"的字典序排序；质量状态仍可随既有
    /// 运行态快照读取，但不参与选择、不展示，也不会写入新的质量样本，
    /// 行为与引入本特性之前的选择结果完全一致，可作为线上快速回退手段。
    #[serde(default = "default_account_quality_aware_scheduling_enabled")]
    pub quality_aware_scheduling_enabled: bool,
    /// 质量 EWMA 平滑系数，有效窗口约为最近 `1/alpha` 个请求。
    #[serde(default = "default_account_quality_ewma_alpha")]
    pub quality_ewma_alpha: f64,
    /// 质量样本有效期；超过该时长无请求则质量数据过期并回到中性值。
    #[serde(default = "default_account_quality_sample_ttl_secs")]
    pub quality_sample_ttl_secs: u64,
    /// 参与质量评分所需的最少样本数；不足时按中性值处理，避免冷启动误判。
    #[serde(default = "default_account_quality_min_samples")]
    pub quality_min_samples: u64,
    /// 优先级权重（分数越低越优先）。
    #[serde(default = "default_account_quality_priority_weight")]
    pub quality_priority_weight: f64,
    /// 负载率权重。
    #[serde(default = "default_account_quality_load_weight")]
    pub quality_load_weight: f64,
    /// 失败率权重。
    ///
    /// 量级刻意显著高于延迟权重：报错是比"慢"严重得多的问题，
    /// 必须能压过首字延迟的倾向，但仍保持在同一个连续可比空间内。
    #[serde(default = "default_account_quality_error_weight")]
    pub quality_error_weight: f64,
    /// 相对首字延迟权重（以候选集中位数为 1.0 的相对值）。
    #[serde(default = "default_account_quality_latency_weight")]
    pub quality_latency_weight: f64,
    /// 临时避让权重。
    #[serde(default = "default_account_quality_probation_weight")]
    pub quality_probation_weight: f64,
    /// 候选池大小 K：在分数最优的 K 个候选里加权随机，避免惊群。
    #[serde(default = "default_account_quality_top_k")]
    pub quality_top_k: u32,
    /// 持续劣化判定窗口。
    #[serde(default = "default_account_degrade_window_secs")]
    pub degrade_window_secs: u64,
    /// 触发临时降级的失败率阈值。
    #[serde(default = "default_account_degrade_error_rate_threshold")]
    pub degrade_error_rate_threshold: f64,
    /// 临时降级时长。
    #[serde(default = "default_account_degrade_probation_secs")]
    pub degrade_probation_secs: u64,
    /// 连续劣化指数退避后的最长降级时长。
    #[serde(default = "default_account_max_probation_secs")]
    pub max_probation_secs: u64,
    /// 降级期保留的探测流量比例（百分比）。
    ///
    /// 这是"不是真冷却"的落地：被降级的账号仍保留少量真实流量，
    /// 否则它永远不会产生新样本来证明自己已经恢复。
    #[serde(default = "default_account_probe_share_percent")]
    pub probe_share_percent: u32,
    /// 恢复爬坡时长；降级到期后流量线性回升，避免瞬间重新打满。
    #[serde(default = "default_account_recovery_ramp_secs")]
    pub recovery_ramp_secs: u64,
    #[serde(default)]
    pub auto_disable_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_disable_on_auth_error: bool,
    #[serde(default = "default_true")]
    pub auto_disable_on_security_lock: bool,
    #[serde(default)]
    pub auto_disable_on_quota_exhausted: bool,
    #[serde(default)]
    pub auto_disable_on_misconfigured_endpoint: bool,
    #[serde(default = "default_account_auto_disable_failure_threshold")]
    pub auto_disable_failure_threshold: u32,
    #[serde(default = "default_account_auto_disable_window_secs")]
    pub auto_disable_window_secs: u64,
    #[serde(default)]
    pub auto_disable_duration_secs: u64,
    /// 账号限流类错误的历史兼容冷却秒数。
    ///
    /// 当前普通上游错误默认只写短期健康降权，不写池级冷却；该值只在
    /// 严格临时不可调度或兼容诊断路径中作为时间提示。
    #[serde(default = "default_account_rate_limit_cooldown_secs")]
    pub rate_limit_cooldown_secs: u64,
    /// 账号服务器错误的历史兼容冷却秒数。
    #[serde(default = "default_account_server_error_cooldown_secs")]
    pub server_error_cooldown_secs: u64,
    /// 账号网络错误的历史兼容冷却秒数。
    #[serde(default = "default_account_network_error_cooldown_secs")]
    pub network_error_cooldown_secs: u64,
    /// 账号协议错误的历史兼容冷却秒数。
    #[serde(default = "default_account_protocol_error_cooldown_secs")]
    pub protocol_error_cooldown_secs: u64,
    #[serde(default)]
    pub model_unavailable_cooldown_mode: ModelUnavailableCooldownMode,
    #[serde(default = "default_account_model_unavailable_cooldown_secs")]
    pub model_unavailable_cooldown_secs: u64,
    #[serde(default = "default_account_request_timeout_secs")]
    pub request_timeout_secs: u64,
    #[serde(default)]
    pub stream_request_timeout_secs: u64,
    #[serde(default = "default_account_stream_idle_timeout_secs")]
    pub stream_idle_timeout_secs: u64,
    /// 账号流式响应首个语义输出（文本、tool_use、结束）的最长等待秒数，从发出请求算起。
    ///
    /// 超时且尚未向下游提交任何内容时，按首输出前失败处理并换池或回落本地；0 表示不限制。
    /// 现网 2026-10-21：同一账号成功请求的总耗时 p95 为 107 秒，而失败请求在无输出状态下
    /// 中位等待 144–261 秒，客户端先放弃。默认 120 秒，覆盖正常长首字，同时远早于上述失败形态。
    #[serde(default = "default_account_stream_first_output_timeout_secs")]
    pub stream_first_output_timeout_secs: u64,
    /// 账号流式响应在有效语义输出前出现 error/断流/idle 时是否允许换池恢复。
    ///
    /// 该开关只覆盖“尚未向下游提交有效内容”的安全窗口。单个账号可以通过
    /// `preOutputStreamRetryMode` 覆盖为启用或禁用；默认继承全局值。
    #[serde(default = "default_account_stream_pre_output_retry_enabled")]
    pub stream_pre_output_retry_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_disable_on_channel_disabled: bool,
    #[serde(default = "default_account_usage_projection_uplift_percent")]
    pub usage_projection_uplift_percent: u32,
    #[serde(default = "default_true")]
    pub usage_projection_cost_floor_enabled: bool,
    #[serde(default = "default_account_usage_projection_cost_floor_margin_percent")]
    pub usage_projection_cost_floor_margin_percent: u32,
    #[serde(default)]
    pub usage_projection_output_uplift_min_tokens: i32,
    #[serde(default)]
    pub usage_projection_output_uplift_percent: u32,
    #[serde(default)]
    pub stream_response_mode: StreamResponseMode,
    /// 账号 usage 诊断文件记录。默认关闭，只用于生产临时排查上游原始
    /// usage/响应形状与本系统解析结果不一致的问题。
    #[serde(default)]
    pub usage_debug_enabled: bool,
    #[serde(default = "default_account_usage_debug_dir")]
    pub usage_debug_dir: String,
    #[serde(default = "default_account_usage_debug_max_body_bytes")]
    pub usage_debug_max_body_bytes: u32,
    #[serde(default = "default_account_usage_debug_max_files")]
    pub usage_debug_max_files: u32,
    /// 账号 wire/交互诊断文件记录。默认关闭，用于临时排查 Claude Code CLI
    /// 空回、流式终止、追问未进入上游请求、以及 downstream SSE 形状问题。
    #[serde(default)]
    pub wire_debug_enabled: bool,
    #[serde(default = "default_account_wire_debug_dir")]
    pub wire_debug_dir: String,
    #[serde(default = "default_account_wire_debug_max_body_bytes")]
    pub wire_debug_max_body_bytes: u32,
    #[serde(default = "default_account_wire_debug_max_files")]
    pub wire_debug_max_files: u32,
}

impl Default for AccountsConfig {
    fn default() -> Self {
        Self {
            routes: RoutesConfig::default(),
            transport_proxy_url: None,
            transport_proxy_username: None,
            transport_proxy_password: None,
            enabled: true,
            global_max_concurrent_requests: default_account_global_max_concurrent_requests(),
            max_queued_requests: default_account_max_queued_requests(),
            platforms: BTreeMap::new(),
            capacity_mode: CapacityMode::default(),
            dispatch_max_wait_secs: default_account_dispatch_max_wait_secs(),
            retry_max_attempts: default_account_retry_max_attempts(),
            retry_status_codes: default_account_retry_status_codes(),
            fingerprint_probe_answer: false,
            knowledge_ladder_answer: false,
            server_tool_loop: true,
            identity_guard: false,
            structured_answer: true,
            identity_answer: true,
            seed_identity_prompt: false,
            retry_on_network_error: true,
            retry_on_protocol_error: true,
            same_pool_retry_count: default_account_same_pool_retry_count(),
            same_pool_retry_status_codes: default_account_same_pool_retry_status_codes(),
            same_pool_retry_delay_ms: default_account_same_pool_retry_delay_ms(),
            transient_failure_priority_penalty: default_account_transient_failure_priority_penalty(
            ),
            quality_aware_scheduling_enabled: default_account_quality_aware_scheduling_enabled(),
            quality_ewma_alpha: default_account_quality_ewma_alpha(),
            quality_sample_ttl_secs: default_account_quality_sample_ttl_secs(),
            quality_min_samples: default_account_quality_min_samples(),
            quality_priority_weight: default_account_quality_priority_weight(),
            quality_load_weight: default_account_quality_load_weight(),
            quality_error_weight: default_account_quality_error_weight(),
            quality_latency_weight: default_account_quality_latency_weight(),
            quality_probation_weight: default_account_quality_probation_weight(),
            quality_top_k: default_account_quality_top_k(),
            degrade_window_secs: default_account_degrade_window_secs(),
            degrade_error_rate_threshold: default_account_degrade_error_rate_threshold(),
            degrade_probation_secs: default_account_degrade_probation_secs(),
            max_probation_secs: default_account_max_probation_secs(),
            probe_share_percent: default_account_probe_share_percent(),
            recovery_ramp_secs: default_account_recovery_ramp_secs(),
            auto_disable_enabled: false,
            auto_disable_on_auth_error: true,
            auto_disable_on_security_lock: true,
            auto_disable_on_quota_exhausted: false,
            auto_disable_on_misconfigured_endpoint: false,
            auto_disable_failure_threshold: default_account_auto_disable_failure_threshold(),
            auto_disable_window_secs: default_account_auto_disable_window_secs(),
            auto_disable_duration_secs: 0,
            rate_limit_cooldown_secs: default_account_rate_limit_cooldown_secs(),
            server_error_cooldown_secs: default_account_server_error_cooldown_secs(),
            network_error_cooldown_secs: default_account_network_error_cooldown_secs(),
            protocol_error_cooldown_secs: default_account_protocol_error_cooldown_secs(),
            model_unavailable_cooldown_mode: ModelUnavailableCooldownMode::default(),
            model_unavailable_cooldown_secs: default_account_model_unavailable_cooldown_secs(),
            request_timeout_secs: default_account_request_timeout_secs(),
            stream_request_timeout_secs: 0,
            stream_idle_timeout_secs: default_account_stream_idle_timeout_secs(),
            stream_first_output_timeout_secs: default_account_stream_first_output_timeout_secs(),
            stream_pre_output_retry_enabled: default_account_stream_pre_output_retry_enabled(),
            auto_disable_on_channel_disabled: true,
            usage_projection_uplift_percent: default_account_usage_projection_uplift_percent(),
            usage_projection_cost_floor_enabled: true,
            usage_projection_cost_floor_margin_percent:
                default_account_usage_projection_cost_floor_margin_percent(),
            usage_projection_output_uplift_min_tokens: 0,
            usage_projection_output_uplift_percent: 0,
            stream_response_mode: StreamResponseMode::default(),
            usage_debug_enabled: false,
            usage_debug_dir: default_account_usage_debug_dir(),
            usage_debug_max_body_bytes: default_account_usage_debug_max_body_bytes(),
            usage_debug_max_files: default_account_usage_debug_max_files(),
            wire_debug_enabled: false,
            wire_debug_dir: default_account_wire_debug_dir(),
            wire_debug_max_body_bytes: default_account_wire_debug_max_body_bytes(),
            wire_debug_max_files: default_account_wire_debug_max_files(),
        }
    }
}

impl AccountsConfig {
    pub fn effective_global_max_concurrent_requests(&self, platform: Platform) -> u32 {
        self.platforms
            .get(&platform)
            .and_then(|capacity| capacity.global_max_concurrent_requests)
            .unwrap_or(self.global_max_concurrent_requests)
    }

    pub fn effective_max_queued_requests(&self, platform: Platform) -> u32 {
        self.platforms
            .get(&platform)
            .and_then(|capacity| capacity.max_queued_requests)
            .unwrap_or(self.max_queued_requests)
    }

    /// Return a finite external capacity wait even when a legacy or API client
    /// submits zero. Keeping this bound at runtime prevents a stale config from
    /// turning a local scheduler outage into an indefinitely queued request.
    pub fn effective_dispatch_max_wait_secs(&self) -> u64 {
        if self.dispatch_max_wait_secs == 0 {
            default_account_dispatch_max_wait_secs()
        } else {
            self.dispatch_max_wait_secs
        }
    }

    pub fn same_pool_retry_status_codes(&self) -> BTreeSet<u16> {
        self.same_pool_retry_status_codes
            .iter()
            .copied()
            .filter(|code| (100..=599).contains(code))
            .collect()
    }

    pub fn retry_status_codes(&self) -> BTreeSet<u16> {
        self.retry_status_codes
            .iter()
            .copied()
            .filter(|code| (100..=599).contains(code))
            .collect()
    }
}

pub(crate) fn route_policy_allows(mode: RouteRuleMode, rules: &[String], endpoint: &str) -> bool {
    match mode {
        RouteRuleMode::AllowAll => true,
        RouteRuleMode::AllowList => rules.iter().any(|rule| route_rule_matches(rule, endpoint)),
        RouteRuleMode::DenyList => !rules.iter().any(|rule| route_rule_matches(rule, endpoint)),
    }
}

pub(crate) fn validate_accounts_config(config: &AccountsConfig) -> Result<(), String> {
    for (platform, capacity) in &config.platforms {
        if capacity
            .global_max_concurrent_requests
            .is_some_and(|value| value > 100_000)
        {
            return Err(format!(
                "platforms.{}.globalMaxConcurrentRequests 不能大于 100000",
                platform.as_str()
            ));
        }
        if capacity
            .max_queued_requests
            .is_some_and(|value| value > 100_000)
        {
            return Err(format!(
                "platforms.{}.maxQueuedRequests 不能大于 100000",
                platform.as_str()
            ));
        }
    }
    if config.global_max_concurrent_requests > 100_000 {
        return Err("globalMaxConcurrentRequests 不能大于 100000".to_string());
    }
    if config.max_queued_requests > 100_000 {
        return Err("maxQueuedRequests 不能大于 100000".to_string());
    }
    if config.dispatch_max_wait_secs > 86_400 {
        return Err("dispatchMaxWaitSecs 不能大于 86400".to_string());
    }
    if config.retry_max_attempts > 10_000 {
        return Err("retryMaxAttempts 不能大于 10000".to_string());
    }
    if config
        .retry_status_codes
        .iter()
        .any(|code| !(100..=599).contains(code))
    {
        return Err("retryStatusCodes 只能包含 100 到 599 的 HTTP 状态码".to_string());
    }
    if config.retry_status_codes.len() > 100 {
        return Err("retryStatusCodes 不能超过 100 个".to_string());
    }
    if config.same_pool_retry_count > 10 {
        return Err("samePoolRetryCount 不能大于 10".to_string());
    }
    if config.same_pool_retry_delay_ms > 60_000 {
        return Err("samePoolRetryDelayMs 不能大于 60000".to_string());
    }
    if config
        .same_pool_retry_status_codes
        .iter()
        .any(|code| !(100..=599).contains(code))
    {
        return Err("samePoolRetryStatusCodes 只能包含 100 到 599 的 HTTP 状态码".to_string());
    }
    if config.same_pool_retry_status_codes.len() > 100 {
        return Err("samePoolRetryStatusCodes 不能超过 100 个".to_string());
    }
    if config.transient_failure_priority_penalty > 10_000 {
        return Err("transientFailurePriorityPenalty 不能大于 10000".to_string());
    }

    if !(0.01..=1.0).contains(&config.quality_ewma_alpha) {
        return Err("qualityEwmaAlpha 必须在 0.01 到 1 之间".to_string());
    }
    for (label, weight) in [
        ("qualityPriorityWeight", config.quality_priority_weight),
        ("qualityLoadWeight", config.quality_load_weight),
        ("qualityErrorWeight", config.quality_error_weight),
        ("qualityLatencyWeight", config.quality_latency_weight),
        ("qualityProbationWeight", config.quality_probation_weight),
    ] {
        if !weight.is_finite() || weight < 0.0 {
            return Err(format!("{label} 必须是大于等于 0 的有限数"));
        }
        if weight > 1_000_000.0 {
            return Err(format!("{label} 不能大于 1000000"));
        }
    }
    if config.quality_top_k > 100 {
        return Err("qualityTopK 不能大于 100".to_string());
    }
    if config.quality_min_samples > 10_000 {
        return Err("qualityMinSamples 不能大于 10000".to_string());
    }
    if config.quality_sample_ttl_secs > 86_400 {
        return Err("qualitySampleTtlSecs 不能大于 86400".to_string());
    }
    if config.degrade_window_secs > 86_400 {
        return Err("degradeWindowSecs 不能大于 86400".to_string());
    }
    if !(0.0..=1.0).contains(&config.degrade_error_rate_threshold) {
        return Err("degradeErrorRateThreshold 必须在 0 到 1 之间".to_string());
    }
    if config.degrade_probation_secs > 86_400 {
        return Err("degradeProbationSecs 不能大于 86400".to_string());
    }
    if config.max_probation_secs > 86_400 {
        return Err("maxProbationSecs 不能大于 86400".to_string());
    }
    // 避让上限必须不小于单次避让时长，否则指数退避的上限语义自相矛盾。
    if config.max_probation_secs < config.degrade_probation_secs {
        return Err("maxProbationSecs 不能小于 degradeProbationSecs".to_string());
    }
    if config.probe_share_percent > 100 {
        return Err("probeSharePercent 不能大于 100".to_string());
    }
    if config.recovery_ramp_secs > 86_400 {
        return Err("recoveryRampSecs 不能大于 86400".to_string());
    }

    if config.auto_disable_failure_threshold == 0 || config.auto_disable_failure_threshold > 10_000
    {
        return Err("autoDisableFailureThreshold 必须在 1 到 10000 之间".to_string());
    }
    if config.auto_disable_window_secs == 0 || config.auto_disable_window_secs > 24 * 60 * 60 {
        return Err("autoDisableWindowSecs 必须在 1 到 86400 之间".to_string());
    }
    if config.auto_disable_duration_secs > 365 * 24 * 60 * 60 {
        return Err("autoDisableDurationSecs 不能超过 365 天".to_string());
    }
    if config.rate_limit_cooldown_secs == 0
        || config.server_error_cooldown_secs == 0
        || config.network_error_cooldown_secs == 0
        || config.protocol_error_cooldown_secs == 0
        || config.model_unavailable_cooldown_secs == 0
    {
        return Err("账号错误冷却秒数必须大于 0".to_string());
    }
    if config.request_timeout_secs > 86_400 {
        return Err("requestTimeoutSecs 不能大于 86400".to_string());
    }
    if config.stream_request_timeout_secs > 86_400 {
        return Err("streamRequestTimeoutSecs 不能大于 86400".to_string());
    }
    if config.stream_idle_timeout_secs > 86_400 {
        return Err("streamIdleTimeoutSecs 不能大于 86400".to_string());
    }
    if config.stream_first_output_timeout_secs > 86_400 {
        return Err("streamFirstOutputTimeoutSecs 不能大于 86400".to_string());
    }
    if config.usage_projection_uplift_percent > 200 {
        return Err("usageProjectionUpliftPercent 不能大于 200".to_string());
    }
    if config.usage_projection_cost_floor_margin_percent > 200 {
        return Err("usageProjectionCostFloorMarginPercent 不能大于 200".to_string());
    }
    if config.usage_projection_output_uplift_min_tokens < 0 {
        return Err("usageProjectionOutputUpliftMinTokens 不能小于 0".to_string());
    }
    if config.usage_projection_output_uplift_percent > 200 {
        return Err("usageProjectionOutputUpliftPercent 不能大于 200".to_string());
    }
    if config.usage_debug_dir.chars().count() > 512 {
        return Err("usageDebugDir 不能超过 512 个字符".to_string());
    }
    if config.usage_debug_max_body_bytes > 1024 * 1024 {
        return Err("usageDebugMaxBodyBytes 不能大于 1048576".to_string());
    }
    if config.usage_debug_max_files > 100_000 {
        return Err("usageDebugMaxFiles 不能大于 100000".to_string());
    }
    if config.wire_debug_dir.chars().count() > 512 {
        return Err("wireDebugDir 不能超过 512 个字符".to_string());
    }
    if config.wire_debug_max_body_bytes > 1024 * 1024 {
        return Err("wireDebugMaxBodyBytes 不能大于 1048576".to_string());
    }
    if config.wire_debug_max_files > 100_000 {
        return Err("wireDebugMaxFiles 不能大于 100000".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod platform_capacity_tests {
    use super::*;

    #[test]
    fn legacy_accounts_config_omits_empty_platform_overrides() {
        let config: AccountsConfig = serde_json::from_value(serde_json::json!({
            "globalMaxConcurrentRequests": 17,
            "maxQueuedRequests": 23,
        }))
        .unwrap();
        assert!(config.platforms.is_empty());
        assert_eq!(
            config.effective_global_max_concurrent_requests(Platform::Claude),
            17
        );
        assert_eq!(config.effective_max_queued_requests(Platform::Claude), 23);
        assert!(
            serde_json::to_value(config)
                .unwrap()
                .get("platforms")
                .is_none()
        );
        assert!(
            serde_json::to_value(AccountsConfig::default())
                .unwrap()
                .get("platforms")
                .is_none()
        );
    }

    #[test]
    fn platform_capacity_overrides_preserve_zero_and_per_field_fallback() {
        let mut config: AccountsConfig = serde_json::from_value(serde_json::json!({
            "globalMaxConcurrentRequests": 17,
            "maxQueuedRequests": 23,
            "platforms": {"claude": {"globalMaxConcurrentRequests": 0}}
        }))
        .unwrap();
        assert_eq!(
            config.effective_global_max_concurrent_requests(Platform::Claude),
            0
        );
        assert_eq!(config.effective_max_queued_requests(Platform::Claude), 23);
        config
            .platforms
            .get_mut(&Platform::Claude)
            .unwrap()
            .max_queued_requests = Some(0);
        assert_eq!(config.effective_max_queued_requests(Platform::Claude), 0);
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(
            value["platforms"]["claude"]["globalMaxConcurrentRequests"],
            0
        );
        assert_eq!(value["platforms"]["claude"]["maxQueuedRequests"], 0);
        let decoded: AccountsConfig = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, config);
    }

    #[test]
    fn platform_capacity_validation_checks_each_override_boundary() {
        let mut config = AccountsConfig::default();
        config.platforms.insert(
            Platform::Claude,
            PlatformCapacityOverride {
                global_max_concurrent_requests: Some(100_000),
                max_queued_requests: Some(100_000),
            },
        );
        validate_accounts_config(&config).unwrap();
        config
            .platforms
            .get_mut(&Platform::Claude)
            .unwrap()
            .global_max_concurrent_requests = Some(100_001);
        assert!(
            validate_accounts_config(&config)
                .unwrap_err()
                .contains("platforms.claude.globalMaxConcurrentRequests")
        );
        config
            .platforms
            .get_mut(&Platform::Claude)
            .unwrap()
            .global_max_concurrent_requests = None;
        config
            .platforms
            .get_mut(&Platform::Claude)
            .unwrap()
            .max_queued_requests = Some(100_001);
        assert!(
            validate_accounts_config(&config)
                .unwrap_err()
                .contains("platforms.claude.maxQueuedRequests")
        );
    }
}

#[cfg(test)]
#[path = "accounts_platform_g2_tests.rs"]
mod accounts_platform_g2_tests;
