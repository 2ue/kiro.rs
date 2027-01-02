use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub use super::kiro_rs_tool_plus::{
    KiroRsToolPlusCachePolicy, SelectedUsageShaping, SuppressedCreationTarget, UsageFieldShaping,
    UsageShapingProfile,
};
pub use super::prompt_injection::{
    InjectionId, PromptInjectionConfig, ResolvedInjections, RouteFeatureSet, RouteFeaturesConfig,
    UpstreamKind,
};
pub use super::reasoning_guard::ReasoningExtractionGuard;
pub use super::request_screening::RequestScreeningConfig;

use crate::anthropic::{
    inference_attempt_budget::DEFAULT_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS,
    payload_guard::KIRO_DEFAULT_MAX_PAYLOAD_WEIGHT,
};

pub(crate) const DEFAULT_TOKEN_REFRESH_MAX_RPM: u32 = 60;
pub(crate) const MIN_TOKEN_REFRESH_MAX_RPM: u32 = 1;
pub(crate) const MAX_TOKEN_REFRESH_MAX_RPM: u32 = 6_000;
pub(crate) const DEFAULT_TOKEN_REFRESH_BURST: u32 = 8;
pub(crate) const MIN_TOKEN_REFRESH_BURST: u32 = 1;
pub(crate) const MAX_TOKEN_REFRESH_BURST: u32 = 256;
pub(crate) const DEFAULT_TOKEN_REFRESH_BACKGROUND_ENABLED: bool = true;
pub(crate) const DEFAULT_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS: u64 = 60;
pub(crate) const MIN_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS: u64 = 10;
pub(crate) const MAX_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS: u64 = 3_600;
pub(crate) const DEFAULT_TOKEN_REFRESH_BACKGROUND_LEAD_SECS: u64 = 600;
pub(crate) const MIN_TOKEN_REFRESH_BACKGROUND_LEAD_SECS: u64 = 60;
pub(crate) const MAX_TOKEN_REFRESH_BACKGROUND_LEAD_SECS: u64 = 3_600;
/// 后台 Token 刷新错峰抖动的默认上限（秒）。实际带宽会被钳制到
/// `tokenRefreshBackgroundLeadSecs - 60`，保证刷新仍发生在过期前至少 60 秒。
pub(crate) const DEFAULT_TOKEN_REFRESH_BACKGROUND_JITTER_MAX_SECS: u64 = 900;
pub(crate) const DEFAULT_INVENTORY_RENEW_MIN_INTERVAL_SECS: u64 = 6 * 3_600;
pub(crate) const MIN_INVENTORY_RENEW_MIN_INTERVAL_SECS: u64 = 3_600;
pub(crate) const MAX_INVENTORY_RENEW_MIN_INTERVAL_SECS: u64 = 7 * 24 * 3_600;
pub(crate) const DEFAULT_INVENTORY_RENEW_MAX_PER_PASS: u32 = 10;
pub(crate) const MIN_INVENTORY_RENEW_MAX_PER_PASS: u32 = 1;
pub(crate) const MAX_INVENTORY_RENEW_MAX_PER_PASS: u32 = 200;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum TlsBackend {
    Rustls,
    NativeTls,
}

impl Default for TlsBackend {
    fn default() -> Self {
        Self::Rustls
    }
}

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

/// 上游请求压缩配置。
///
/// 默认总开关关闭；如果启用，默认只执行低风险的 whitespace 压缩。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompressionConfig {
    #[serde(default)]
    pub enabled: bool,

    #[serde(default = "default_true")]
    pub whitespace_compression: bool,
}

/// Kiro payload shaping 配置。
///
/// 该配置只处理旧历史和可安全压缩的冗余内容；默认不截断当前用户消息、
/// 当前合法 tool_result、当前 document/PDF 或当前图片。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OversizedImageHandling {
    #[default]
    DropWithPlaceholder,
    Reject,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageProcessingMode {
    #[default]
    Safe,
    Light,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImageProcessingConfig {
    #[serde(default)]
    pub mode: ImageProcessingMode,

    #[serde(default = "default_true")]
    pub safe_materialize_file_sources: bool,

    #[serde(default = "default_true")]
    pub safe_download_remote_sources: bool,

    #[serde(default = "default_true")]
    pub safe_normalize_base64_media_types: bool,

    /// 是否在发给上游前压缩过大的图片（默认关闭）。打开后，长边超过 `resize_max_long_side` 或
    /// base64 长度超过 `resize_max_bytes` 的 PNG/JPEG/WebP 图片会等比缩小并重新编码为 JPEG；
    /// GIF 不处理，失败时保留原图。只在本地多模态预处理阶段执行：直接转发给外部池的请求
    /// （原样转发路径）不经过这一步，保持原图。
    #[serde(default)]
    pub resize_enabled: bool,

    /// 压缩后的长边上限（像素）。
    #[serde(default = "default_image_resize_max_long_side")]
    pub resize_max_long_side: u32,

    /// 压缩目标：base64 编码后的字节数上限。
    #[serde(default = "default_image_resize_max_bytes")]
    pub resize_max_bytes: usize,

    /// 重新编码为 JPEG 时的初始画质（1..=100）。
    #[serde(default = "default_image_resize_jpeg_quality")]
    pub resize_jpeg_quality: u8,
}

pub const IMAGE_RESIZE_MIN_LONG_SIDE: u32 = 256;
pub const IMAGE_RESIZE_MAX_LONG_SIDE: u32 = 8000;
pub const IMAGE_RESIZE_MIN_BYTES: usize = 32 * 1024;
pub const IMAGE_RESIZE_MAX_BYTES: usize = 5 * 1024 * 1024;

fn default_image_resize_max_long_side() -> u32 {
    1568
}

fn default_image_resize_max_bytes() -> usize {
    400_000
}

fn default_image_resize_jpeg_quality() -> u8 {
    85
}

impl Default for ImageProcessingConfig {
    fn default() -> Self {
        Self {
            mode: ImageProcessingMode::Safe,
            safe_materialize_file_sources: true,
            safe_download_remote_sources: true,
            safe_normalize_base64_media_types: true,
            resize_enabled: false,
            resize_max_long_side: default_image_resize_max_long_side(),
            resize_max_bytes: default_image_resize_max_bytes(),
            resize_jpeg_quality: default_image_resize_jpeg_quality(),
        }
    }
}

impl ImageProcessingConfig {
    pub fn normalized(self) -> Self {
        let resize = Self {
            resize_max_long_side: self
                .resize_max_long_side
                .clamp(IMAGE_RESIZE_MIN_LONG_SIDE, IMAGE_RESIZE_MAX_LONG_SIDE),
            resize_max_bytes: self
                .resize_max_bytes
                .clamp(IMAGE_RESIZE_MIN_BYTES, IMAGE_RESIZE_MAX_BYTES),
            resize_jpeg_quality: self.resize_jpeg_quality.clamp(40, 100),
            ..self
        };
        match resize.mode {
            ImageProcessingMode::Safe => resize,
            ImageProcessingMode::Light => Self {
                mode: ImageProcessingMode::Light,
                safe_materialize_file_sources: false,
                safe_download_remote_sources: false,
                safe_normalize_base64_media_types: false,
                ..resize
            },
        }
    }
}

pub const DEFAULT_TOOL_SCHEMA_KEY_VALIDATION_REGEX: &str = "^[a-zA-Z0-9_.-]{1,64}$";

/// Anthropic `system` 折叠进 Kiro 会话的方式。
///
/// Kiro 的上游协议没有 `system` 字段（见 `ConversationState`），只能把 Anthropic 的 system
/// 折进 user 内容。`pair` 保持 Claude Code 兼容行为：system 作为一条 user 消息，再补一条
/// assistant 确认，历史里因此存在模型从未说过的一句话。`inline` 直接并进第一条用户消息，
/// 不造任何假回合，输入结构更接近原厂请求，代价是不再有"助手已确认指令"这一层。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SystemFoldMode {
    #[default]
    Pair,
    Inline,
}

fn default_tool_schema_key_validation_regex() -> String {
    DEFAULT_TOOL_SCHEMA_KEY_VALIDATION_REGEX.to_string()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolSchemaKeyMappingMode {
    /// 清洗不符合目标正则的 schema property key，并在响应 tool_use.input 中映射回原始 key。
    #[default]
    Sanitize,
    /// 检测到不符合目标正则的 schema property key 时直接本地拒绝，不发给上游。
    Reject,
    /// 完全保持旧行为，不校验、不清洗、不反向映射。
    Disabled,
}

/// 本地 Anthropic -> Kiro body 转换能力开关。
///
/// 这些开关只影响本地凭据路径的 Kiro 协议转换器。外部池 raw body 透传不会进入
/// 这些转换阶段；外部池 normalized body 仍按外部池自己的 body/model/usage 配置处理。
/// 默认全部开启以保持旧行为。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BodyConversionConfig {
    /// 规范化工具 input_schema，移除 Kiro/上游容易拒绝的 OpenAPI/Zod/MCP 扩展字段。
    #[serde(default = "default_true")]
    pub tool_schema_normalization: bool,

    /// 将不符合 Kiro 工具名约束的名称清洗/缩短，并维护响应反向映射。
    #[serde(default = "default_true")]
    pub tool_name_mapping: bool,

    /// 工具名已满足 Kiro 约束（ASCII 字母开头，只含字母、数字、`_`、`-`，不超过 63 字符）时原样透传，
    /// 只对非法或超长名称做映射。关闭时回到旧的 camelCase + Hash 全量改写。
    #[serde(default = "default_true")]
    pub tool_name_verbatim_when_valid: bool,

    /// 工具 input_schema property key 映射策略。
    ///
    /// `sanitize` 仅清洗不匹配 `tool_schema_key_validation_regex` 的 key，合法 key 原样保留且不建映射；
    /// `reject` 在发现非法 key 时本地 400；`disabled` 保持旧行为。
    #[serde(default)]
    pub tool_schema_key_mapping: ToolSchemaKeyMappingMode,

    /// 工具 input_schema property key 合法性正则。默认来自问题分析文档。
    ///
    /// 只在 `tool_schema_key_mapping` 为 `sanitize` 或 `reject` 时使用。
    #[serde(default = "default_tool_schema_key_validation_regex")]
    pub tool_schema_key_validation_regex: String,

    /// 结构化处理 Anthropic tool_choice：按 none=0、any=N、named=1 过滤当前工具，并在响应侧
    /// 拦截本轮不允许的调用（含 `disable_parallel_tool_use`）。对应的提示词由注入项
    /// `toolChoicePrefix` / `toolChoiceTurnReminder` 单独控制。
    #[serde(default = "default_true")]
    pub tool_choice_steering: bool,

    /// 旧配置字段，只用于迁移：分块写入策略的第二道开关，现在由注入项单独控制。
    #[serde(default, skip_serializing)]
    pub chunked_tool_policy: Option<bool>,

    /// 旧配置字段，只用于迁移：thinking 兼容提示的第二道开关，现在由注入项单独控制。
    #[serde(default, skip_serializing)]
    pub thinking_prompt_controls: Option<bool>,

    /// 对支持 Kiro 原生 reasoning/outputConfig 的模型上报 additionalModelRequestFields。
    #[serde(default = "default_true")]
    pub native_reasoning_fields: bool,

    /// 为没有 Kiro 原生 reasoning 签名的 Claude Code thinking 块生成确定性的
    /// 兼容签名标记。该标记只在回传给客户端时出现，历史回放会在发往 Kiro 前剥离。
    #[serde(default = "default_true")]
    pub synthetic_thinking_signatures: bool,

    /// 按官方时间线回包：thinking 块、合成签名与正文的顺序和官方 API 一致。
    ///
    /// 强制映射路由本来就按官方时间线回包，这里决定其余路由的 thinking 块是否带官方
    /// 形态签名；关掉之后响应不带签名，签名协议类检测会直接判 0。保持默认关闭以免改变
    /// 既有部署的行为，满分配置和运行时页面都会把它打开。
    #[serde(default)]
    pub official_thinking_timeline: bool,

    /// Anthropic `system` 折叠进 Kiro 会话的方式，见 [`SystemFoldMode`]。
    #[serde(default)]
    pub system_fold: SystemFoldMode,

    /// 修复或文本化不严格配对的 tool_use/tool_result，减少 Kiro 400。
    #[serde(default = "default_true")]
    pub tool_pairing_repair: bool,

    /// 为历史中出现但当前 tools 缺失的工具补占位定义。
    #[serde(default = "default_true")]
    pub history_placeholder_tools: bool,

    /// 历史里重复出现的同一张图片只发第一次（默认关闭）。
    ///
    /// Claude Code 反复截同一个屏、或工具结果里多次返回同一张图时，历史会带上很多份完全相同的
    /// base64。打开后从第二份起换成一行文字说明，减少请求体积和输入 token；当前这一轮的图片
    /// 总是原样发送。只按图片数据完全相同判断，内容稍有不同就不算重复。
    #[serde(default)]
    pub history_image_dedup: bool,

    /// Anthropic `code_execution_*` 服务端工具的本地受限执行配置。
    ///
    /// 默认关闭。关闭时保持普通 `tool_use` 透传，避免在未配置执行环境时
    /// 改变既有 Kiro 调度行为。
    #[serde(default)]
    pub code_execution: CodeExecutionConfig,

    /// 旧配置字段，只用于迁移：现在由 `routeFeatures` 的 `modelDrivenWebSearch` 控制。
    #[serde(default, skip_serializing)]
    pub model_driven_web_search: Option<ModelDrivenWebSearchConfig>,
}

/// 旧版 WebSearch 模型驱动开关（全局默认 + 按路由覆盖），只用于迁移。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelDrivenWebSearchConfig {
    /// 全局默认值。
    #[serde(default)]
    pub enabled: bool,
    /// 按路由前缀覆盖（`/v1`、`/cc`、`/dfcache/x` ...），按最长前缀匹配。
    #[serde(default)]
    pub path_overrides: BTreeMap<String, bool>,
}

impl Default for BodyConversionConfig {
    fn default() -> Self {
        Self {
            tool_schema_normalization: true,
            tool_name_mapping: true,
            tool_name_verbatim_when_valid: true,
            tool_schema_key_mapping: ToolSchemaKeyMappingMode::Sanitize,
            tool_schema_key_validation_regex: default_tool_schema_key_validation_regex(),
            tool_choice_steering: true,
            chunked_tool_policy: None,
            thinking_prompt_controls: None,
            native_reasoning_fields: true,
            synthetic_thinking_signatures: true,
            official_thinking_timeline: false,
            system_fold: SystemFoldMode::Pair,
            tool_pairing_repair: true,
            history_placeholder_tools: true,
            history_image_dedup: false,
            code_execution: CodeExecutionConfig::default(),
            model_driven_web_search: None,
        }
    }
}

/// Claude Code 服务端代码执行的受限本地执行器配置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodeExecutionConfig {
    /// 是否启用代码执行转换。
    #[serde(default)]
    pub enabled: bool,
    /// 按请求路径前缀覆盖全局值，使用最长前缀匹配。
    #[serde(default)]
    pub path_overrides: BTreeMap<String, bool>,
    /// 单次执行超时时间，范围会在执行器内收口。
    #[serde(default = "default_code_execution_timeout_ms")]
    pub timeout_ms: u64,
    /// stdout/stderr 各自最多返回的字节数。
    #[serde(default = "default_code_execution_max_output_bytes")]
    pub max_output_bytes: usize,
    /// 允许提交给解释器的最大代码字节数。
    #[serde(default = "default_code_execution_max_code_bytes")]
    pub max_code_bytes: usize,
}

impl Default for CodeExecutionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path_overrides: BTreeMap::new(),
            timeout_ms: default_code_execution_timeout_ms(),
            max_output_bytes: default_code_execution_max_output_bytes(),
            max_code_bytes: default_code_execution_max_code_bytes(),
        }
    }
}

impl CodeExecutionConfig {
    pub fn enabled_for_route(&self, endpoint: &str) -> bool {
        self.path_overrides
            .iter()
            .filter_map(|(prefix, enabled)| {
                normalize_reported_usage_path_prefix(prefix).map(|prefix| (prefix, *enabled))
            })
            .filter(|(prefix, _)| reported_usage_path_matches(prefix, endpoint))
            .max_by_key(|(prefix, _)| prefix.len())
            .map_or(self.enabled, |(_, enabled)| enabled)
    }
}

fn default_code_execution_timeout_ms() -> u64 {
    5_000
}

fn default_code_execution_max_output_bytes() -> usize {
    16 * 1024
}

fn default_code_execution_max_code_bytes() -> usize {
    64 * 1024
}

/// 请求参数兼容开关（`localRequestCompat`）。
///
/// 每一项对应一种「客户端发了严格校验不收的写法时怎么处理」的行为：开着就改写后继续，
/// 关掉就交给严格校验（多数情况下返回 400）。已有的兼容行为默认开启，零配置时与之前完全
/// 一致；新增的兼容默认也开启，因为它们只把原本会被拒绝或计费的请求改成可用。
///
/// 改写发生在请求入口、选路之前，本地账号和外部池都会收到改写后的请求体；外部池的
/// 参数透传方式不受这里影响。
/// effort 的三项兼容独立于思考计算“保持原样”：合法值与未传值不动，
/// 非法值只按各自兼容开关修复；关闭相应开关仍走原严格校验。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalRequestCompatConfig {
    /// `output_config.effort: "none"`（不区分大小写、忽略首尾空白）视为未指定并删除。已有行为。
    pub drop_effort_none: bool,
    /// `thinking.type: "between_tools"` 改为 `adaptive`。已有行为。
    pub thinking_type_aliases: bool,
    /// thinking 预算与 max_tokens 不匹配时自动修复（预算过小抬到 1024、超出时扩大 max_tokens
    /// 或收紧预算、adaptive/disabled 去掉 budget）。合法预算保持原样；选择保留请求预算
    /// 不会覆盖此兼容开关，自定义默认预算与强制思考策略仍优先。
    pub repair_thinking_budget: bool,
    /// `messages` 里的 system/developer 角色并入 system 提示词，其他未知角色丢弃。已有行为。
    pub normalize_message_roles: bool,
    /// 消息 content 的标量、null、单对象、数组里的非对象元素归一成标准形状。已有行为。
    pub normalize_message_content: bool,
    /// 新增：`output_config.effort` 大小写或首尾空白不规范时改成标准写法（`" High "` → `high`）。
    pub normalize_effort_case: bool,
    /// 新增：`output_config.effort` 为空串或不认识的值时删除该字段，按未指定处理，
    /// 不再返回 `output_config.effort must be one of` 的 400。
    pub drop_unknown_effort: bool,
    /// 新增：流式请求超过首输出静默保留期才发出的 `message_start`，usage 填 0。
    ///
    /// 保留期一过就要先给客户端发 200 和 `message_start`，此后若上游空回，下游唯一能看到
    /// 的 usage 就是这里的输入估算，接入方可能据此计费。填 0 后空回不留下任何非零 usage；
    /// 正常请求的最终 usage 仍以 `message_delta` 为准。
    pub zero_usage_on_hold_expired_message_start: bool,
}

impl Default for LocalRequestCompatConfig {
    fn default() -> Self {
        Self {
            drop_effort_none: true,
            thinking_type_aliases: true,
            repair_thinking_budget: true,
            normalize_message_roles: true,
            normalize_message_content: true,
            normalize_effort_case: true,
            drop_unknown_effort: true,
            zero_usage_on_hold_expired_message_start: true,
        }
    }
}

impl LocalRequestCompatConfig {
    /// 是否需要在入口改写 effort 或 thinking.type（任一相关开关打开）。
    pub fn rewrites_reasoning_aliases(&self) -> bool {
        self.drop_effort_none
            || self.thinking_type_aliases
            || self.normalize_effort_case
            || self.drop_unknown_effort
    }
}

pub const DEFAULT_MISSING_MAX_TOKENS_VALUE: i32 = 20_480;
pub const MAX_MISSING_MAX_TOKENS_VALUE: i32 = 200_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MissingMaxTokensPolicy {
    Reject,
    #[default]
    DefaultValue,
}

/// 入口 Messages 请求缺少顶层 max_tokens 时的兼容策略。
///
/// Anthropic Messages 请求使用 max_tokens 表示本次输出上限。默认补一个较小正数，
/// 只为兼容缺字段客户端；不使用 0，也不补过大的值，避免改变成本和输出语义。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MissingMaxTokensConfig {
    #[serde(default)]
    pub policy: MissingMaxTokensPolicy,

    #[serde(default = "default_missing_max_tokens_value")]
    pub default_value: i32,
}

impl Default for MissingMaxTokensConfig {
    fn default() -> Self {
        Self {
            policy: MissingMaxTokensPolicy::DefaultValue,
            default_value: default_missing_max_tokens_value(),
        }
    }
}

impl MissingMaxTokensConfig {
    pub fn normalized(self) -> Self {
        let default_value = if (1..=MAX_MISSING_MAX_TOKENS_VALUE).contains(&self.default_value) {
            self.default_value
        } else {
            default_missing_max_tokens_value()
        };
        Self {
            policy: self.policy,
            default_value,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_MISSING_MAX_TOKENS_VALUE).contains(&self.default_value) {
            return Err(format!(
                "missingMaxTokens.defaultValue 必须在 1 到 {} 之间",
                MAX_MISSING_MAX_TOKENS_VALUE
            ));
        }
        Ok(())
    }
}

/// 调度容量加权配置。
///
/// 默认关闭；关闭时请求热路径不会为了容量加权额外估算 token，也不会改变并发/RPM
/// 口径。开启后，调用方在已经完成必要 body 处理时传入一个粗略 token 量级，
/// 调度器按 tiers 映射成容量单位。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WeightedCapacityConfig {
    #[serde(default)]
    pub enabled: bool,

    /// 单请求最多消耗多少容量单位，防止极端上下文导致 Redis 写入和调度计数放大。
    #[serde(default = "default_weighted_capacity_max_units")]
    pub max_units_per_request: u32,

    /// token 阈值到容量单位的映射。按 `minTokens` 升序匹配最后一个命中的 tier。
    #[serde(default = "default_weighted_capacity_tiers")]
    pub tiers: Vec<WeightedCapacityTier>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WeightedCapacityTier {
    #[serde(default)]
    pub min_tokens: u32,
    #[serde(default = "default_weighted_capacity_unit")]
    pub units: u32,
}

impl Default for WeightedCapacityConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_units_per_request: default_weighted_capacity_max_units(),
            tiers: default_weighted_capacity_tiers(),
        }
    }
}

impl WeightedCapacityConfig {
    pub fn normalized(&self) -> Self {
        let max_units_per_request = self.max_units_per_request.clamp(1, 64);
        let mut tiers: Vec<_> = self
            .tiers
            .iter()
            .copied()
            .filter(|tier| tier.units > 0)
            .collect();
        if tiers.is_empty() {
            tiers = default_weighted_capacity_tiers();
        }
        tiers.sort_by_key(|tier| tier.min_tokens);
        tiers.dedup_by_key(|tier| tier.min_tokens);
        for tier in &mut tiers {
            tier.units = tier.units.clamp(1, max_units_per_request);
        }
        Self {
            enabled: self.enabled,
            max_units_per_request,
            tiers,
        }
    }

    pub fn units_for_tokens(&self, tokens: u32) -> u32 {
        if !self.enabled {
            return 1;
        }
        let normalized = self.normalized();
        normalized
            .tiers
            .iter()
            .filter(|tier| tokens >= tier.min_tokens)
            .map(|tier| tier.units)
            .last()
            .unwrap_or(1)
            .clamp(1, normalized.max_units_per_request)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.max_units_per_request == 0 || self.max_units_per_request > 64 {
            return Err("weightedCapacity.maxUnitsPerRequest 必须在 1 到 64 之间".to_string());
        }
        let mut seen = BTreeSet::new();
        for tier in &self.tiers {
            if tier.units == 0 || tier.units > self.max_units_per_request {
                return Err(
                    "weightedCapacity.tiers[].units 必须大于 0 且不超过 maxUnitsPerRequest"
                        .to_string(),
                );
            }
            if !seen.insert(tier.min_tokens) {
                return Err("weightedCapacity.tiers[].minTokens 不能重复".to_string());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PayloadShapingConfig {
    #[serde(default = "default_payload_shaping_enabled")]
    pub enabled: bool,

    #[serde(default = "default_true")]
    pub truncate_historical_tool_results: bool,

    #[serde(default = "default_historical_tool_result_max_chars")]
    pub historical_tool_result_max_chars: usize,

    #[serde(default = "default_historical_tool_result_head_lines")]
    pub historical_tool_result_head_lines: usize,

    #[serde(default = "default_historical_tool_result_tail_lines")]
    pub historical_tool_result_tail_lines: usize,

    #[serde(default = "default_true")]
    pub discard_historical_thinking: bool,

    #[serde(default = "default_true")]
    pub compress_tool_definitions: bool,

    #[serde(default = "default_tool_definitions_budget_bytes")]
    pub tool_definitions_budget_bytes: usize,

    #[serde(default = "default_tool_description_max_chars")]
    pub tool_description_max_chars: usize,

    #[serde(default = "default_tool_schema_annotation_max_chars")]
    pub tool_schema_annotation_max_chars: usize,

    #[serde(default = "default_true")]
    pub web_fetch_trim_enabled: bool,

    #[serde(default = "default_web_fetch_body_max_chars")]
    pub web_fetch_body_max_chars: usize,

    #[serde(default)]
    pub fit_current_payload_to_budget: bool,

    #[serde(default)]
    pub truncate_current_tool_results: bool,

    #[serde(default = "default_current_tool_result_max_chars")]
    pub current_tool_result_max_chars: usize,

    #[serde(default)]
    pub truncate_current_user_content: bool,

    #[serde(default = "default_current_user_content_max_chars")]
    pub current_user_content_max_chars: usize,

    #[serde(default)]
    pub truncate_current_documents: bool,

    #[serde(default = "default_current_document_max_chars")]
    pub current_document_max_chars: usize,

    #[serde(default)]
    pub truncate_current_images: bool,

    #[serde(default = "default_current_images_max_bytes")]
    pub current_images_max_bytes: usize,

    #[serde(default)]
    pub oversized_image_handling: OversizedImageHandling,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolFormatDebugConfig {
    /// 是否在 Kiro 上游返回 tool-use 格式错误时记录内部诊断。
    #[serde(default = "default_tool_format_debug_enabled")]
    pub enabled: bool,
    /// JSONL 诊断文件目录。仅用于内部排查，不返回给下游。
    #[serde(default = "default_tool_format_debug_dir")]
    pub dir: String,
    /// 非阻塞写盘队列容量。队列满时丢弃诊断，不阻塞主请求。
    #[serde(default = "default_tool_format_debug_channel_capacity")]
    pub channel_capacity: usize,
    /// 单条 JSONL 最大字节数，超过后会丢弃 samples 保留聚合指标。
    #[serde(default = "default_tool_format_debug_max_record_bytes")]
    pub max_record_bytes: usize,
    /// 每类异常最多记录多少个样本。
    #[serde(default = "default_tool_format_debug_max_samples_per_kind")]
    pub max_samples_per_kind: usize,
    /// 同类记录限流窗口秒数。
    #[serde(default = "default_tool_format_debug_window_secs")]
    pub window_secs: u64,
    /// 每个精确 fingerprint 在窗口内最多写几条完整诊断。
    #[serde(default = "default_tool_format_debug_max_records_per_fingerprint")]
    pub max_records_per_fingerprint: u32,
    /// 每个结构 group 在窗口内最多写几条完整诊断。
    #[serde(default = "default_tool_format_debug_max_records_per_group")]
    pub max_records_per_group: u32,
    /// 全局窗口内最多写几条完整诊断。
    #[serde(default = "default_tool_format_debug_max_records_global")]
    pub max_records_global: u32,
    /// 诊断字段中的字符串最大字节数。
    #[serde(default = "default_tool_format_debug_max_string_bytes")]
    pub max_string_bytes: usize,
    /// 是否在采样命中的 tool-use 格式错误诊断中记录实际发送失败的 Kiro 请求体。
    #[serde(default = "default_tool_format_debug_capture_request_body")]
    pub capture_request_body: bool,
    /// 单条诊断中最多保留多少字节的请求体内容。
    #[serde(default = "default_tool_format_debug_max_request_body_bytes")]
    pub max_request_body_bytes: usize,
    /// 同一限流窗口内最多有多少条诊断可以包含请求体内容。
    #[serde(default = "default_tool_format_debug_max_request_body_records_per_window")]
    pub max_request_body_records_per_window: u32,
    /// 诊断文件按时间滚动的间隔秒数。
    #[serde(default = "default_tool_format_debug_roll_interval_secs")]
    pub roll_interval_secs: u64,
    /// 单个诊断文件最大字节数，超过后在同一时间分片内递增序号滚动。
    #[serde(default = "default_tool_format_debug_max_file_bytes")]
    pub max_file_bytes: u64,
}

impl Default for ToolFormatDebugConfig {
    fn default() -> Self {
        Self {
            enabled: default_tool_format_debug_enabled(),
            dir: default_tool_format_debug_dir(),
            channel_capacity: default_tool_format_debug_channel_capacity(),
            max_record_bytes: default_tool_format_debug_max_record_bytes(),
            max_samples_per_kind: default_tool_format_debug_max_samples_per_kind(),
            window_secs: default_tool_format_debug_window_secs(),
            max_records_per_fingerprint: default_tool_format_debug_max_records_per_fingerprint(),
            max_records_per_group: default_tool_format_debug_max_records_per_group(),
            max_records_global: default_tool_format_debug_max_records_global(),
            max_string_bytes: default_tool_format_debug_max_string_bytes(),
            capture_request_body: default_tool_format_debug_capture_request_body(),
            max_request_body_bytes: default_tool_format_debug_max_request_body_bytes(),
            max_request_body_records_per_window:
                default_tool_format_debug_max_request_body_records_per_window(),
            roll_interval_secs: default_tool_format_debug_roll_interval_secs(),
            max_file_bytes: default_tool_format_debug_max_file_bytes(),
        }
    }
}

impl ToolFormatDebugConfig {
    pub fn normalized(&self) -> Self {
        let max_record_bytes = self.max_record_bytes.clamp(1024, 1024 * 1024);
        let max_buffered_records_by_bytes = ((64 * 1024 * 1024) / max_record_bytes).max(1);
        let channel_capacity = self
            .channel_capacity
            .clamp(1, 1024)
            .min(max_buffered_records_by_bytes);

        Self {
            enabled: self.enabled,
            dir: if self.dir.trim().is_empty() {
                default_tool_format_debug_dir()
            } else {
                self.dir.trim().to_string()
            },
            channel_capacity,
            max_record_bytes,
            max_samples_per_kind: self.max_samples_per_kind.min(100),
            window_secs: self.window_secs.clamp(1, 86_400),
            max_records_per_fingerprint: self.max_records_per_fingerprint.min(1_000),
            max_records_per_group: self.max_records_per_group.min(10_000),
            max_records_global: self.max_records_global.min(10_000),
            max_string_bytes: self.max_string_bytes.clamp(32, 4096),
            capture_request_body: self.capture_request_body,
            max_request_body_bytes: normalize_tool_format_debug_request_body_bytes(
                self.max_request_body_bytes,
            ),
            max_request_body_records_per_window: self.max_request_body_records_per_window.min(100),
            roll_interval_secs: self.roll_interval_secs.clamp(60, 86_400),
            max_file_bytes: normalize_tool_format_debug_max_file_bytes(self.max_file_bytes),
        }
    }
}

/// 定向请求抓取（见 `anthropic::request_capture`）。每条记录一个 JSON 文件，含完整请求体，
/// 只用于内部排查和本地回放，不写入 usage 数据库。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RequestCaptureConfig {
    /// 总开关，默认关闭。
    pub enabled: bool,
    /// 抓取目录；空回和 tool_choice 分别写入 `usage-only/`、`tool-choice/` 子目录。
    pub dir: String,
    /// 首输出前重试用完仍空回的本地请求：记录客户端请求体和发给 Kiro 的请求体。
    pub usage_only: bool,
    /// 注入了 tool_choice 指令的请求：记录客户端收到的回复，并标出提到策略的回复。
    pub tool_choice: bool,
    /// 每个子目录最多保留的文件数，超出后删除最旧的。
    pub max_files: u32,
    /// 每个请求体或回复正文最多保留的字节数。
    pub max_body_bytes: usize,
}

pub const REQUEST_CAPTURE_MAX_FILES_LIMIT: u32 = 2_000;
pub const REQUEST_CAPTURE_MAX_BODY_BYTES_LIMIT: usize = 8 * 1024 * 1024;

impl Default for RequestCaptureConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: "logs/request-capture".to_string(),
            usage_only: true,
            tool_choice: true,
            max_files: 200,
            max_body_bytes: 2 * 1024 * 1024,
        }
    }
}

impl RequestCaptureConfig {
    pub fn normalized(&self) -> Self {
        let dir = self.dir.trim();
        Self {
            enabled: self.enabled,
            dir: if dir.is_empty() {
                Self::default().dir
            } else {
                dir.to_string()
            },
            usage_only: self.usage_only,
            tool_choice: self.tool_choice,
            max_files: self.max_files.clamp(1, REQUEST_CAPTURE_MAX_FILES_LIMIT),
            max_body_bytes: self
                .max_body_bytes
                .clamp(1024, REQUEST_CAPTURE_MAX_BODY_BYTES_LIMIT),
        }
    }

    /// The directory is editable from the admin page and receives full request bodies, so it
    /// must stay inside the working directory (Docker: `/app`, next to the other diagnostics).
    pub fn validate(&self) -> Result<(), String> {
        let path = std::path::Path::new(self.dir.trim());
        let escapes = path.components().any(|component| {
            !matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        });
        if escapes {
            return Err(
                "requestCapture.dir 必须是工作目录内的相对路径（例如 logs/request-capture），不能以 / 开头或包含 ..".to_string(),
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PayloadShapingConfigPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub truncate_historical_tool_results: Option<bool>,
    #[serde(default)]
    pub historical_tool_result_max_chars: Option<usize>,
    #[serde(default)]
    pub historical_tool_result_head_lines: Option<usize>,
    #[serde(default)]
    pub historical_tool_result_tail_lines: Option<usize>,
    #[serde(default)]
    pub discard_historical_thinking: Option<bool>,
    #[serde(default)]
    pub compress_tool_definitions: Option<bool>,
    #[serde(default)]
    pub tool_definitions_budget_bytes: Option<usize>,
    #[serde(default)]
    pub tool_description_max_chars: Option<usize>,
    #[serde(default)]
    pub tool_schema_annotation_max_chars: Option<usize>,
    #[serde(default)]
    pub web_fetch_trim_enabled: Option<bool>,
    #[serde(default)]
    pub web_fetch_body_max_chars: Option<usize>,
    #[serde(default)]
    pub fit_current_payload_to_budget: Option<bool>,
    #[serde(default)]
    pub truncate_current_tool_results: Option<bool>,
    #[serde(default)]
    pub current_tool_result_max_chars: Option<usize>,
    #[serde(default)]
    pub truncate_current_user_content: Option<bool>,
    #[serde(default)]
    pub current_user_content_max_chars: Option<usize>,
    #[serde(default)]
    pub truncate_current_documents: Option<bool>,
    #[serde(default)]
    pub current_document_max_chars: Option<usize>,
    #[serde(default)]
    pub truncate_current_images: Option<bool>,
    #[serde(default)]
    pub current_images_max_bytes: Option<usize>,
    #[serde(default)]
    pub oversized_image_handling: Option<OversizedImageHandling>,
}

impl PayloadShapingConfigPatch {
    pub fn apply_to(self, mut config: PayloadShapingConfig) -> PayloadShapingConfig {
        if let Some(value) = self.enabled {
            config.enabled = value;
        }
        if let Some(value) = self.truncate_historical_tool_results {
            config.truncate_historical_tool_results = value;
        }
        if let Some(value) = self.historical_tool_result_max_chars {
            config.historical_tool_result_max_chars = value;
        }
        if let Some(value) = self.historical_tool_result_head_lines {
            config.historical_tool_result_head_lines = value;
        }
        if let Some(value) = self.historical_tool_result_tail_lines {
            config.historical_tool_result_tail_lines = value;
        }
        if let Some(value) = self.discard_historical_thinking {
            config.discard_historical_thinking = value;
        }
        if let Some(value) = self.compress_tool_definitions {
            config.compress_tool_definitions = value;
        }
        if let Some(value) = self.tool_definitions_budget_bytes {
            config.tool_definitions_budget_bytes = value;
        }
        if let Some(value) = self.tool_description_max_chars {
            config.tool_description_max_chars = value;
        }
        if let Some(value) = self.tool_schema_annotation_max_chars {
            config.tool_schema_annotation_max_chars = value;
        }
        if let Some(value) = self.web_fetch_trim_enabled {
            config.web_fetch_trim_enabled = value;
        }
        if let Some(value) = self.web_fetch_body_max_chars {
            config.web_fetch_body_max_chars = value;
        }
        if let Some(value) = self.fit_current_payload_to_budget {
            config.fit_current_payload_to_budget = value;
        }
        if let Some(value) = self.truncate_current_tool_results {
            config.truncate_current_tool_results = value;
        }
        if let Some(value) = self.current_tool_result_max_chars {
            config.current_tool_result_max_chars = value;
        }
        if let Some(value) = self.truncate_current_user_content {
            config.truncate_current_user_content = value;
        }
        if let Some(value) = self.current_user_content_max_chars {
            config.current_user_content_max_chars = value;
        }
        if let Some(value) = self.truncate_current_documents {
            config.truncate_current_documents = value;
        }
        if let Some(value) = self.current_document_max_chars {
            config.current_document_max_chars = value;
        }
        if let Some(value) = self.truncate_current_images {
            config.truncate_current_images = value;
        }
        if let Some(value) = self.current_images_max_bytes {
            config.current_images_max_bytes = value;
        }
        if let Some(value) = self.oversized_image_handling {
            config.oversized_image_handling = value;
        }
        config
    }
}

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

    fn validate(&self, label: &str) -> Result<(), String> {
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
    /// 外部池非流式响应会保持上游 usage 原样返回，本地凭证会使用上游 metadata 原始 usage。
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

    fn validate(&self, label: &str) -> Result<(), String> {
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

    #[serde(default)]
    pub path_overrides: BTreeMap<String, ReportedUsagePathPolicy>,
}

impl Default for ReportedUsageConfig {
    fn default() -> Self {
        let mut path_overrides = BTreeMap::new();
        path_overrides.insert(
            "/cc".to_string(),
            ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(3_000, 1.2),
                ..ReportedUsagePathPolicy::default()
            },
        );
        path_overrides.insert(
            "/ha".to_string(),
            ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(96),
                ..ReportedUsagePathPolicy::default()
            },
        );

        Self {
            default: ReportedUsagePathPolicy::default(),
            path_overrides,
        }
    }
}

impl ReportedUsageConfig {
    pub fn normalized(&self) -> Self {
        let path_overrides = self
            .path_overrides
            .iter()
            .filter_map(|(prefix, policy)| {
                normalize_reported_usage_path_prefix(prefix)
                    .map(|prefix| (prefix, policy.normalized()))
            })
            .collect();

        Self {
            default: self.default.normalized(),
            path_overrides,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.default.validate("默认上报策略")?;
        for (prefix, policy) in &self.path_overrides {
            let Some(normalized_prefix) = normalize_reported_usage_path_prefix(prefix) else {
                return Err("路径覆盖前缀不能为空".to_string());
            };
            policy.validate(&format!("路径 {} 上报策略", normalized_prefix))?;
        }
        Ok(())
    }

    pub fn policy_for_path(&self, path: &str) -> ReportedUsagePathPolicy {
        let normalized = self.normalized();
        normalized
            .path_overrides
            .iter()
            .filter(|(prefix, _)| reported_usage_path_matches(prefix, path))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, policy)| policy.clone())
            .unwrap_or(normalized.default)
    }

    pub fn path_override_for_path(&self, path: &str) -> Option<ReportedUsagePathPolicy> {
        let normalized = self.normalized();
        normalized
            .path_overrides
            .iter()
            .filter(|(prefix, _)| reported_usage_path_matches(prefix, path))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, policy)| policy.clone())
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

    fn validate_with_label(self, label: &str) -> Result<(), String> {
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
    fn apply_to(self, mut policy: CacheSimulationPolicy) -> CacheSimulationPolicy {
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

    fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.target_read_ratio.is_none()
            && self.token_scale.is_none()
            && self.max_simulated_input_tokens.is_none()
            && self.cap_jitter_min_tokens.is_none()
            && self.cap_jitter_max_tokens.is_none()
            && self.scale_min_input_tokens.is_none()
    }

    fn validate_raw(&self, label: &str) -> Result<(), String> {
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
pub struct CachePointPolicy {
    #[serde(default = "default_kiro_cache_point_enabled")]
    pub enabled: bool,
    #[serde(default = "default_kiro_cache_point_tools_only")]
    pub tools_only: bool,
    #[serde(default = "default_kiro_cache_point_record_plan")]
    pub record_plan: bool,
}

impl Default for CachePointPolicy {
    fn default() -> Self {
        Self {
            enabled: default_kiro_cache_point_enabled(),
            tools_only: default_kiro_cache_point_tools_only(),
            record_plan: default_kiro_cache_point_record_plan(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CachePointPolicyPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub tools_only: Option<bool>,
    #[serde(default)]
    pub record_plan: Option<bool>,
}

impl CachePointPolicyPatch {
    fn apply_to(self, mut policy: CachePointPolicy) -> CachePointPolicy {
        if let Some(value) = self.enabled {
            policy.enabled = value;
        }
        if let Some(value) = self.tools_only {
            policy.tools_only = value;
        }
        if let Some(value) = self.record_plan {
            policy.record_plan = value;
        }
        policy
    }

    fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.tools_only.is_none() && self.record_plan.is_none()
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
    fn apply_to(self, mut policy: CacheBoundsPolicy) -> CacheBoundsPolicy {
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

    fn is_empty(&self) -> bool {
        self.max_entries_per_account.is_none()
            && self.max_entries_global.is_none()
            && self.entry_ttl_secs.is_none()
            && self.estimated_bytes_limit.is_none()
    }

    fn validate_raw(&self, label: &str) -> Result<(), String> {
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

/// 下游 usage 缓存写入时长（5 分钟 / 1 小时）；外部池上游缓存标记始终显式使用 5m。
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
    /// 仅外部池：渠道返回了 1 小时写入就按 1 小时；渠道只有 5 分钟写入或没有拆分时视为未标记，
    /// 改为跟随请求标记，请求也未指定按 5 分钟。
    #[serde(rename = "upstream_then_request_default_5m")]
    UpstreamThenRequestDefault5m,
}

impl CacheTtlMode {
    /// 本地账号没有渠道标记，渠道优先模式退化为"跟随请求，未指定按 5 分钟"。
    pub fn for_local(self) -> Self {
        match self {
            Self::UpstreamThenRequestDefault5m => Self::FollowRequestDefault5m,
            other => other,
        }
    }
}

/// 路由缓存策略的写入时长设置：本地账号和外部池分开配置。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheTtlPolicy {
    #[serde(default)]
    pub local: CacheTtlMode,
    #[serde(default)]
    pub external_pool: CacheTtlMode,
}

impl CacheTtlPolicy {
    pub fn validate(self, label: &str) -> Result<(), String> {
        if self.local == CacheTtlMode::UpstreamThenRequestDefault5m {
            return Err(format!(
                "{label}.local 不支持 upstream_then_request_default_5m（本地账号没有渠道标记）"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheTtlPolicyPatch {
    #[serde(default)]
    pub local: Option<CacheTtlMode>,
    #[serde(default)]
    pub external_pool: Option<CacheTtlMode>,
}

impl CacheTtlPolicyPatch {
    fn apply_to(self, mut policy: CacheTtlPolicy) -> CacheTtlPolicy {
        if let Some(value) = self.local {
            policy.local = value;
        }
        if let Some(value) = self.external_pool {
            policy.external_pool = value;
        }
        policy
    }

    fn is_empty(&self) -> bool {
        self.local.is_none() && self.external_pool.is_none()
    }

    fn validate_raw(&self, label: &str) -> Result<(), String> {
        if self.local == Some(CacheTtlMode::UpstreamThenRequestDefault5m) {
            return Err(format!(
                "{label}.local 不支持 upstream_then_request_default_5m（本地账号没有渠道标记）"
            ));
        }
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
    fn apply_to(self, mut policy: ColdRequestGuardPolicy) -> ColdRequestGuardPolicy {
        if let Some(value) = self.enabled {
            policy.enabled = value;
        }
        policy
    }

    fn is_empty(&self) -> bool {
        self.enabled.is_none()
    }
}

/// 上游返回 200 但 usage 里输入或输出为 0 时的估算修复。所有缓存策略共用，只对按路由策略整形
/// usage 的外部池账号生效（透传上游 usage 的外部池与本地账号不改）。估算值在整形之前写回上游 usage，之后照常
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

fn default_zero_usage_min_tokens() -> i32 {
    1
}

fn default_zero_usage_max_tokens() -> i32 {
    20
}

fn default_zero_usage_ratio_percent() -> f64 {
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
    fn apply_to(self, mut policy: ZeroUsageRepairPolicy) -> ZeroUsageRepairPolicy {
        if let Some(patch) = self.input {
            policy.input = patch.apply_to(policy.input);
        }
        if let Some(patch) = self.output {
            policy.output = patch.apply_to(policy.output);
        }
        policy
    }

    fn is_empty(&self) -> bool {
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
    fn apply_to(self, mut policy: ZeroUsageSidePolicy) -> ZeroUsageSidePolicy {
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

    fn is_empty(&self) -> bool {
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
    fn apply_to(self, mut policy: CacheHitShapingPolicy) -> CacheHitShapingPolicy {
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

    fn is_empty(&self) -> bool {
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

    fn validate_raw(&self, label: &str) -> Result<(), String> {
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
pub struct KiroRsToolCachePolicy {
    #[serde(default = "default_kiro_rs_tool_coverage_ratio")]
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
    #[serde(default = "default_kiro_rs_tool_reported_input_min_tokens")]
    pub reported_input_min_tokens: i32,
    #[serde(default = "default_kiro_rs_tool_reported_input_max_tokens")]
    pub reported_input_max_tokens: i32,
}

impl Default for KiroRsToolCachePolicy {
    fn default() -> Self {
        Self {
            coverage_ratio: default_kiro_rs_tool_coverage_ratio(),
            max_coverage_tokens: 0,
            incremental_create_enabled: true,
            max_new_creation_tokens_per_request: 0,
            cache_current_user_stable_prefix: false,
            current_user_stable_prefix_max_tokens: 0,
            reported_input_min_tokens: default_kiro_rs_tool_reported_input_min_tokens(),
            reported_input_max_tokens: default_kiro_rs_tool_reported_input_max_tokens(),
        }
    }
}

impl KiroRsToolCachePolicy {
    pub fn normalized(mut self) -> Self {
        if !self.coverage_ratio.is_finite() {
            self.coverage_ratio = default_kiro_rs_tool_coverage_ratio();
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
pub struct KiroRsToolCachePolicyPatch {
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

impl KiroRsToolCachePolicyPatch {
    fn apply_to(self, mut policy: KiroRsToolCachePolicy) -> KiroRsToolCachePolicy {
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

    fn is_empty(&self) -> bool {
        self.coverage_ratio.is_none()
            && self.max_coverage_tokens.is_none()
            && self.incremental_create_enabled.is_none()
            && self.max_new_creation_tokens_per_request.is_none()
            && self.cache_current_user_stable_prefix.is_none()
            && self.current_user_stable_prefix_max_tokens.is_none()
            && self.reported_input_min_tokens.is_none()
            && self.reported_input_max_tokens.is_none()
    }

    fn validate_raw(&self, label: &str) -> Result<(), String> {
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
    fn apply_to(self, mut policy: StableSegmentCachePolicy) -> StableSegmentCachePolicy {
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

    fn is_empty(&self) -> bool {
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

    fn validate_raw(&self, label: &str) -> Result<(), String> {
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
    pub cache_point: Option<CachePointPolicyPatch>,
    #[serde(default)]
    pub bounds: Option<CacheBoundsPolicyPatch>,
    #[serde(default)]
    pub kiro_rs_tool: Option<KiroRsToolCachePolicyPatch>,
    /// Kiro-RS Tool Plus 策略参数；整体替换，缺失字段取默认值。
    #[serde(default)]
    pub kiro_rs_tool_plus: Option<KiroRsToolPlusCachePolicy>,
    /// Boxed: the patch has ~25 optional fields and `CachePolicyConfig` embeds this struct
    /// several times, which otherwise bloats every `Config` copy on debug-build stacks.
    #[serde(default)]
    pub stable_segment: Option<Box<StableSegmentCachePolicyPatch>>,
    #[serde(default)]
    pub hit_shaping: Option<CacheHitShapingPolicyPatch>,
    #[serde(default)]
    pub cold_request_guard: Option<ColdRequestGuardPolicyPatch>,
    /// 上游输入或输出为 0 时的估算修复（外部池）；所有缓存策略都生效。
    #[serde(default)]
    pub zero_usage_repair: Option<ZeroUsageRepairPolicyPatch>,
    /// 缓存写入时长；所有缓存策略都生效（no_cache 无写入，不受影响）。
    #[serde(default)]
    pub cache_ttl: Option<CacheTtlPolicyPatch>,
}

impl CacheRoutePolicyPatch {
    fn explicit_cache_type(&self) -> PromptCacheStrategyType {
        self.cache_type
            .unwrap_or(PromptCacheStrategyType::CurrentHighCache)
    }

    fn apply_fields_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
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
        if let Some(patch) = self.cache_point {
            policy.cache_point = patch.apply_to(policy.cache_point);
        }
        if let Some(patch) = self.bounds {
            policy.bounds = patch.apply_to(policy.bounds);
        }
        if let Some(patch) = self.kiro_rs_tool {
            policy.kiro_rs_tool = patch.apply_to(policy.kiro_rs_tool);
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

    fn apply_route_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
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
        if let Some(patch) = &self.kiro_rs_tool {
            patch.validate_raw(&format!("{label}.kiroRsTool"))?;
        }
        if let Some(policy) = &self.kiro_rs_tool_plus {
            policy.validate(&format!("{label}.kiroRsToolPlus"))?;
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

    fn apply_fields_for_strategy(&self, policy: CacheRoutePolicy) -> CacheRoutePolicy {
        match policy.cache_type {
            PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => {
                self.apply_no_cache_fields_to(policy)
            }
            PromptCacheStrategyType::CurrentHighCache
            | PromptCacheStrategyType::BoundedHighCache => self.apply_fields_to(policy),
            PromptCacheStrategyType::KiroRsTool => self.apply_kiro_rs_tool_fields_to(policy),
            PromptCacheStrategyType::KiroRsToolPlus => {
                self.apply_kiro_rs_tool_plus_fields_to(policy)
            }
            PromptCacheStrategyType::StableSegmentCache => {
                self.apply_stable_segment_fields_to(policy)
            }
        }
    }

    fn apply_no_cache_fields_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
        policy.reported_usage = ReportedUsagePathPolicy::disabled().normalized();
        if let Some(patch) = self.zero_usage_repair {
            policy.zero_usage_repair = patch.apply_to(policy.zero_usage_repair);
        }
        policy.normalized()
    }

    fn apply_kiro_rs_tool_fields_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
        if let Some(cache_type) = self.cache_type {
            policy.cache_type = cache_type;
        }
        if let Some(reported_usage) = &self.reported_usage {
            policy.reported_usage = reported_usage.normalized();
        }
        if let Some(patch) = self.cache_point {
            policy.cache_point = patch.apply_to(policy.cache_point);
        }
        if let Some(patch) = self.bounds {
            policy.bounds = patch.apply_to(policy.bounds);
        }
        if let Some(patch) = self.kiro_rs_tool {
            policy.kiro_rs_tool = patch.apply_to(policy.kiro_rs_tool);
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
    fn apply_kiro_rs_tool_plus_fields_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
        if let Some(cache_type) = self.cache_type {
            policy.cache_type = cache_type;
        }
        if let Some(patch) = self.cache_point {
            policy.cache_point = patch.apply_to(policy.cache_point);
        }
        if let Some(patch) = self.bounds {
            policy.bounds = patch.apply_to(policy.bounds);
        }
        if let Some(plus) = self.kiro_rs_tool_plus {
            policy.kiro_rs_tool_plus = plus.normalized();
        }
        if let Some(patch) = self.cache_ttl {
            policy.cache_ttl = patch.apply_to(policy.cache_ttl);
        }
        if let Some(patch) = self.zero_usage_repair {
            policy.zero_usage_repair = patch.apply_to(policy.zero_usage_repair);
        }
        policy.normalized()
    }

    fn apply_stable_segment_fields_to(&self, mut policy: CacheRoutePolicy) -> CacheRoutePolicy {
        if let Some(cache_type) = self.cache_type {
            policy.cache_type = cache_type;
        }
        if let Some(reported_usage) = &self.reported_usage {
            policy.reported_usage = reported_usage.normalized();
        }
        if let Some(patch) = self.cache_point {
            policy.cache_point = patch.apply_to(policy.cache_point);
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

    fn affects_cache_state(&self) -> bool {
        self.cache_type.is_some_and(|cache_type| {
            !matches!(
                cache_type,
                PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough
            )
        }) || self.route_namespace.is_some()
            || self.simulation.is_some()
            || self.creation_control.is_some()
            || self.cache_point.is_some()
            || self.bounds.is_some()
            || self.kiro_rs_tool.is_some()
            || self.kiro_rs_tool_plus.is_some()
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
                .cache_point
                .as_ref()
                .is_none_or(CachePointPolicyPatch::is_empty)
            && self
                .bounds
                .as_ref()
                .is_none_or(CacheBoundsPolicyPatch::is_empty)
            && self
                .kiro_rs_tool
                .as_ref()
                .is_none_or(KiroRsToolCachePolicyPatch::is_empty)
            && self.kiro_rs_tool_plus.is_none()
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
    /// 真正的无缓存：请求侧剥掉 `cache_control`，上游不缓存，用量里没有缓存读写。
    NoCache,
    /// 不整形：请求原样发给上游（`cache_control` 保留），usage 也原样透传。
    Passthrough,
    #[default]
    CurrentHighCache,
    KiroRsTool,
    StableSegmentCache,
    KiroRsToolPlus,
    /// 上下限优先的本地模拟缓存：模拟、前缀追踪、reportedUsage、creationControl、hitShaping
    /// 与 `current_high_cache` 相同，但各字段上下限是最终约束，计费只在范围内补，
    /// 补不上的差额跨请求记账。
    BoundedHighCache,
}

impl PromptCacheStrategyType {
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
    pub kiro_rs_tool: CacheRoutePolicyPatch,
    #[serde(default)]
    pub stable_segment_cache: CacheRoutePolicyPatch,
    #[serde(default)]
    pub kiro_rs_tool_plus: CacheRoutePolicyPatch,
    /// 上下限优先的本地模拟缓存策略模板（`bounded_high_cache`），不继承 `default`。
    #[serde(default)]
    pub bounded_high_cache: CacheRoutePolicyPatch,
    #[serde(default)]
    pub path_overrides: BTreeMap<String, CacheRoutePolicyPatch>,
}

impl CachePolicyConfig {
    pub fn with_builtin_path_defaults(mut self) -> Self {
        for prefix in ["/v1", "/cc", "/ha"] {
            self.path_overrides
                .entry(prefix.to_string())
                .or_insert_with(|| CacheRoutePolicyPatch {
                    cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                    route_namespace: Some(false),
                    ..CacheRoutePolicyPatch::default()
                });
        }
        self.path_overrides
            .entry("/na".to_string())
            .or_insert_with(|| CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::Passthrough),
                route_namespace: Some(false),
                ..CacheRoutePolicyPatch::default()
            });
        self
    }

    /// v16 迁移：旧 `no_cache` 语义是「不整形、原样透传」，现在由 `passthrough` 承担。
    /// 把所有配置里的 `no_cache` 改写成 `passthrough`，返回是否有改动。
    pub fn migrate_no_cache_to_passthrough(&mut self) -> bool {
        fn rewrite(patch: &mut CacheRoutePolicyPatch) -> bool {
            if patch.cache_type == Some(PromptCacheStrategyType::NoCache) {
                patch.cache_type = Some(PromptCacheStrategyType::Passthrough);
                return true;
            }
            false
        }
        let mut changed = false;
        for patch in [
            &mut self.default,
            &mut self.current_high_cache,
            &mut self.kiro_rs_tool,
            &mut self.stable_segment_cache,
            &mut self.kiro_rs_tool_plus,
            &mut self.bounded_high_cache,
        ] {
            changed |= rewrite(patch);
        }
        for patch in self.path_overrides.values_mut() {
            changed |= rewrite(patch);
        }
        changed
    }

    pub fn with_legacy_defined_cache_route_defaults(mut self, routes: &[String]) -> Self {
        for prefix in normalize_defined_cache_routes(routes) {
            self.path_overrides
                .entry(prefix)
                .or_insert_with(|| CacheRoutePolicyPatch {
                    cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                    route_namespace: Some(true),
                    ..CacheRoutePolicyPatch::default()
                });
        }
        self
    }

    pub fn migrate_builtin_no_cache_routes(&mut self) -> bool {
        false
    }

    pub fn normalized(&self) -> Self {
        let path_overrides = self
            .path_overrides
            .iter()
            .filter_map(|(prefix, policy)| {
                normalize_reported_usage_path_prefix(prefix).map(|prefix| (prefix, policy.clone()))
            })
            .filter(|(_, policy)| !policy.is_empty())
            .collect();
        Self {
            default: self.default.clone(),
            current_high_cache: self.current_high_cache.clone(),
            kiro_rs_tool: self.kiro_rs_tool.clone(),
            stable_segment_cache: self.stable_segment_cache.clone(),
            kiro_rs_tool_plus: self.kiro_rs_tool_plus.clone(),
            bounded_high_cache: self.bounded_high_cache.clone(),
            path_overrides,
        }
    }

    pub fn validate(&self, base: CacheRoutePolicy) -> Result<(), String> {
        self.default
            .validate("当前本地模拟策略兼容参数", base.clone())?;
        self.current_high_cache
            .validate("当前本地模拟策略模板", base.clone())?;
        self.kiro_rs_tool
            .validate("Kiro-RS-Tool 缓存策略模板", base.clone())?;
        self.stable_segment_cache
            .validate("Stable Segment 缓存策略模板", base.clone())?;
        self.kiro_rs_tool_plus
            .validate("Kiro-RS-Tool Plus 缓存策略模板", base.clone())?;
        self.bounded_high_cache
            .validate("上下限优先缓存策略模板", base.clone())?;
        for (prefix, policy) in &self.path_overrides {
            let Some(normalized_prefix) = normalize_reported_usage_path_prefix(prefix) else {
                return Err("缓存策略路径前缀不能为空".to_string());
            };
            policy.validate(&format!("路径 {normalized_prefix} 缓存策略"), base.clone())?;
        }
        Ok(())
    }

    fn current_high_cache_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let policy = self.default.apply_fields_to(base);
        self.current_high_cache.apply_fields_to(policy)
    }

    fn bounded_high_cache_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let mut policy = self.bounded_high_cache.apply_fields_to(base);
        policy.cache_type = PromptCacheStrategyType::BoundedHighCache;
        policy.normalized()
    }

    fn kiro_rs_tool_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let neutral = CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::KiroRsTool,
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
            cache_point: CachePointPolicy::default(),
            bounds: base.bounds,
            kiro_rs_tool: KiroRsToolCachePolicy::default(),
            stable_segment: base.stable_segment,
            hit_shaping: base.hit_shaping,
            cold_request_guard: base.cold_request_guard,
            kiro_rs_tool_plus: base.kiro_rs_tool_plus,
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        };
        self.kiro_rs_tool.apply_kiro_rs_tool_fields_to(neutral)
    }

    fn stable_segment_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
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
            cache_point: CachePointPolicy::default(),
            bounds: base.bounds,
            kiro_rs_tool: base.kiro_rs_tool,
            stable_segment: StableSegmentCachePolicy::default(),
            hit_shaping: base.hit_shaping,
            cold_request_guard: base.cold_request_guard,
            kiro_rs_tool_plus: base.kiro_rs_tool_plus,
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        };
        self.stable_segment_cache
            .apply_stable_segment_fields_to(neutral)
    }

    fn kiro_rs_tool_plus_template(&self, base: CacheRoutePolicy) -> CacheRoutePolicy {
        let neutral = CacheRoutePolicy {
            cache_type: PromptCacheStrategyType::KiroRsToolPlus,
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
            cache_point: CachePointPolicy::default(),
            bounds: base.bounds,
            kiro_rs_tool: base.kiro_rs_tool,
            stable_segment: base.stable_segment,
            hit_shaping: CacheHitShapingPolicy::disabled(),
            cold_request_guard: ColdRequestGuardPolicy::disabled(),
            kiro_rs_tool_plus: KiroRsToolPlusCachePolicy::default(),
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        };
        self.kiro_rs_tool_plus
            .apply_kiro_rs_tool_plus_fields_to(neutral)
    }

    fn no_cache_policy(
        &self,
        base: CacheRoutePolicy,
        cache_type: PromptCacheStrategyType,
    ) -> CacheRoutePolicy {
        CacheRoutePolicy {
            cache_type,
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
            cache_point: CachePointPolicy {
                enabled: false,
                ..base.cache_point
            },
            bounds: base.bounds,
            kiro_rs_tool: base.kiro_rs_tool,
            stable_segment: base.stable_segment,
            hit_shaping: CacheHitShapingPolicy::disabled(),
            cold_request_guard: ColdRequestGuardPolicy::disabled(),
            kiro_rs_tool_plus: base.kiro_rs_tool_plus,
            cache_ttl: base.cache_ttl,
            zero_usage_repair: base.zero_usage_repair,
        }
        .normalized()
    }

    fn strategy_policy(
        &self,
        strategy_type: PromptCacheStrategyType,
        base: CacheRoutePolicy,
    ) -> CacheRoutePolicy {
        match strategy_type {
            PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => {
                self.no_cache_policy(base, strategy_type)
            }
            PromptCacheStrategyType::CurrentHighCache => {
                let mut policy = self.current_high_cache_template(base);
                policy.cache_type = PromptCacheStrategyType::CurrentHighCache;
                policy.normalized()
            }
            PromptCacheStrategyType::KiroRsTool => {
                let mut policy = self.kiro_rs_tool_template(base);
                policy.cache_type = PromptCacheStrategyType::KiroRsTool;
                policy.normalized()
            }
            PromptCacheStrategyType::StableSegmentCache => {
                let mut policy = self.stable_segment_template(base);
                policy.cache_type = PromptCacheStrategyType::StableSegmentCache;
                policy.normalized()
            }
            PromptCacheStrategyType::KiroRsToolPlus => {
                let mut policy = self.kiro_rs_tool_plus_template(base);
                policy.cache_type = PromptCacheStrategyType::KiroRsToolPlus;
                policy.normalized()
            }
            PromptCacheStrategyType::BoundedHighCache => self.bounded_high_cache_template(base),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CacheRoutePolicy {
    pub cache_type: PromptCacheStrategyType,
    pub simulation: CacheSimulationPolicy,
    pub creation_control: PromptCacheCreationControlConfig,
    pub reported_usage: ReportedUsagePathPolicy,
    pub cache_point: CachePointPolicy,
    pub bounds: CacheBoundsPolicy,
    pub kiro_rs_tool: KiroRsToolCachePolicy,
    pub stable_segment: StableSegmentCachePolicy,
    pub hit_shaping: CacheHitShapingPolicy,
    pub cold_request_guard: ColdRequestGuardPolicy,
    pub kiro_rs_tool_plus: KiroRsToolPlusCachePolicy,
    /// 缓存写入时长（5 分钟 / 1 小时），本地账号与外部池分开设置；所有缓存策略共用。
    pub cache_ttl: CacheTtlPolicy,
    /// 上游输入或输出为 0 时的估算修复（外部池）；所有缓存策略共用。
    pub zero_usage_repair: ZeroUsageRepairPolicy,
}

impl CacheRoutePolicy {
    pub fn normalized(mut self) -> Self {
        self.simulation = self.simulation.normalized();
        self.creation_control = self.creation_control.normalized();
        self.reported_usage = self.reported_usage.normalized();
        self.kiro_rs_tool = self.kiro_rs_tool.normalized();
        self.stable_segment = self.stable_segment.normalized();
        self.hit_shaping = self.hit_shaping.normalized();
        self.kiro_rs_tool_plus = self.kiro_rs_tool_plus.normalized();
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
        self.kiro_rs_tool.validate(&format!("{label}.kiroRsTool"))?;
        self.stable_segment
            .validate(&format!("{label}.stableSegment"))?;
        self.kiro_rs_tool_plus
            .validate(&format!("{label}.kiroRsToolPlus"))?;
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

pub fn resolve_cache_policy_for_path(
    base: CacheRoutePolicy,
    reported_usage: &ReportedUsageConfig,
    cache_policy: &CachePolicyConfig,
    path: &str,
) -> ResolvedCacheRoutePolicy {
    let cache_policy = cache_policy.normalized();
    let mut path_base = base.clone();

    if let Some(reported_usage) = reported_usage.path_override_for_path(path) {
        path_base.reported_usage = reported_usage.normalized();
    }

    let Some((prefix, override_policy)) = cache_policy
        .path_overrides
        .iter()
        .filter(|(prefix, _)| reported_usage_path_matches(prefix, path))
        .max_by_key(|(prefix, _)| prefix.len())
    else {
        return ResolvedCacheRoutePolicy {
            policy: cache_policy.no_cache_policy(path_base, PromptCacheStrategyType::NoCache),
            namespace: None,
        };
    };

    let cache_type = override_policy.explicit_cache_type();
    let mut policy = cache_policy.strategy_policy(cache_type, path_base);
    if override_policy.reported_usage.is_none() {
        if let Some(reported_usage) = reported_usage.path_override_for_path(path) {
            policy.reported_usage = reported_usage.normalized();
        }
    }
    let policy = override_policy.apply_fields_for_strategy(policy);
    let namespace = match cache_type {
        PromptCacheStrategyType::NoCache | PromptCacheStrategyType::Passthrough => None,
        PromptCacheStrategyType::KiroRsTool | PromptCacheStrategyType::KiroRsToolPlus => {
            Some(prefix.clone())
        }
        PromptCacheStrategyType::StableSegmentCache => override_policy
            .route_namespace
            .unwrap_or_else(|| override_policy.affects_cache_state())
            .then(|| prefix.clone()),
        PromptCacheStrategyType::CurrentHighCache | PromptCacheStrategyType::BoundedHighCache => {
            override_policy
                .route_namespace
                .unwrap_or_else(|| override_policy.affects_cache_state())
                .then(|| prefix.clone())
        }
    };

    ResolvedCacheRoutePolicy {
        policy: policy.normalized(),
        namespace,
    }
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            whitespace_compression: true,
        }
    }
}

impl Default for PayloadShapingConfig {
    fn default() -> Self {
        Self {
            enabled: default_payload_shaping_enabled(),
            truncate_historical_tool_results: true,
            historical_tool_result_max_chars: default_historical_tool_result_max_chars(),
            historical_tool_result_head_lines: default_historical_tool_result_head_lines(),
            historical_tool_result_tail_lines: default_historical_tool_result_tail_lines(),
            discard_historical_thinking: true,
            compress_tool_definitions: true,
            tool_definitions_budget_bytes: default_tool_definitions_budget_bytes(),
            tool_description_max_chars: default_tool_description_max_chars(),
            tool_schema_annotation_max_chars: default_tool_schema_annotation_max_chars(),
            web_fetch_trim_enabled: true,
            web_fetch_body_max_chars: default_web_fetch_body_max_chars(),
            fit_current_payload_to_budget: false,
            truncate_current_tool_results: false,
            current_tool_result_max_chars: default_current_tool_result_max_chars(),
            truncate_current_user_content: false,
            current_user_content_max_chars: default_current_user_content_max_chars(),
            truncate_current_documents: false,
            current_document_max_chars: default_current_document_max_chars(),
            truncate_current_images: false,
            current_images_max_bytes: default_current_images_max_bytes(),
            oversized_image_handling: OversizedImageHandling::default(),
        }
    }
}

/// Anthropic compatibility profile.
///
/// `claude-code` keeps the pragmatic rewrites needed by Claude Code CLI and
/// the Kiro upstream. `anthropic-strict` minimizes synthetic protocol and
/// prompt rewrites for detector-style checks. `debug` follows `claude-code`
/// behavior but exposes proxy warning headers by default.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CompatProfile {
    ClaudeCode,
    AnthropicStrict,
    Debug,
}

impl Default for CompatProfile {
    fn default() -> Self {
        Self::ClaudeCode
    }
}

impl CompatProfile {
    pub fn is_strict(self) -> bool {
        matches!(self, Self::AnthropicStrict)
    }

    pub fn is_debug(self) -> bool {
        matches!(self, Self::Debug)
    }

    pub fn allows_unsigned_thinking(self) -> bool {
        !self.is_strict()
    }
}

/// Thinking 触发策略。
///
/// `real_request`：客户端请求带 Claude Code 可见 thinking 信号（如 `ultrathink`）时开启
/// thinking 并强制可见输出；`always`：请求未显式关闭 thinking 时一律开启；`off`：只按客户端
/// 显式的 `thinking` 字段处理，代理不自动开启，也不强制可见输出。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingTriggerMode {
    RealRequest,
    Always,
    Off,
}

impl Default for ThinkingTriggerMode {
    fn default() -> Self {
        Self::RealRequest
    }
}

/// Kiro IDE `x-amzn-kiro-agent-mode` header strategy.
///
/// `vibe` preserves the current Kiro IDE / Claude Code compatible behavior.
/// `spec` forces the alternate Kiro planning-oriented mode. `auto` derives the
/// mode from credential protocol metadata: IdC, Enterprise/external IdP and API
/// key credentials stay on `vibe`; social/provider credentials use `spec`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KiroAgentModeStrategy {
    Vibe,
    Spec,
    Auto,
}

impl Default for KiroAgentModeStrategy {
    fn default() -> Self {
        Self::Vibe
    }
}

/// 请求模型解析策略。
///
/// `compatible` 保持当前 Claude Code 兼容行为：允许 `sonnet`、`opus`、
/// `default` 等短别名，也允许把同 family 的旧版/未来模型名映射到当前
/// Kiro 上游可用模型。`alias_only` 只允许精确模型和显式别名，不做
/// 宽松 family 归一化。`exact_only` 只允许模型能力目录里的精确模型 ID。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelResolutionMode {
    Compatible,
    AliasOnly,
    ExactOnly,
}

impl Default for ModelResolutionMode {
    fn default() -> Self {
        Self::Compatible
    }
}

impl ModelResolutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compatible => "compatible",
            Self::AliasOnly => "alias_only",
            Self::ExactOnly => "exact_only",
        }
    }

    pub fn allows_family_fallback(self) -> bool {
        matches!(self, Self::Compatible)
    }
}

/// 模型映射规则类型。
///
/// `version_equivalent` 表示同一上游小版本的不同写法，例如
/// `claude-opus-4-8` -> `claude-opus-4.8`。`alias` 表示短别名或显式别名，
/// 例如 `sonnet` -> 当前可用 Sonnet。`fallback` 表示兜底规则，只在精确和
/// 版本等价都没有命中后生效。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelMappingRuleKind {
    VersionEquivalent,
    Alias,
    Fallback,
}

impl Default for ModelMappingRuleKind {
    fn default() -> Self {
        Self::Alias
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelMappingRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub kind: ModelMappingRuleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ModelMappingRule {
    pub fn normalized(mut self) -> Option<Self> {
        self.source = crate::model::model_identity::canonical_model_id(&self.source);
        self.target = crate::model::model_identity::canonical_model_id(&self.target);
        self.note = self
            .note
            .and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string()));
        (!self.source.is_empty() && !self.target.is_empty()).then_some(self)
    }
}

/// 模型映射配置。
///
/// 解析顺序固定为：显式映射 -> 上游模型列表精确匹配 -> 后缀兼容 ->
/// 同版本格式兼容 -> 自动别名/同族跨版本 -> 可选跨族兜底 -> 透传。
/// 关闭 `enabled` 后，规则和自动兼容解析都不生效；关闭自动规则且规则列表为空时，
/// 未精确匹配的模型会直接透传给上游。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelMappingConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_generate_rules: bool,
    /// 允许已知 Claude 模型在同族内跨小版本解析到当前可用模型。
    ///
    /// 例如请求一个已下线的 dated Sonnet 4，目录只有 Sonnet 4.5 时，
    /// 可以选择将请求解析到 4.5。关闭后仍保留同版本的点号/短横线兼容。
    #[serde(default = "default_true")]
    pub allow_version_fallback: bool,
    /// 允许在请求模型所属族完全没有可用模型时跨 Claude 族兜底。
    ///
    /// 默认关闭，避免 Sonnet/Opus/Haiku 之间静默改变能力语义。
    #[serde(default)]
    pub allow_cross_family_fallback: bool,
    #[serde(default)]
    pub rules: Vec<ModelMappingRule>,
}

impl Default for ModelMappingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_generate_rules: true,
            allow_version_fallback: true,
            allow_cross_family_fallback: false,
            rules: Vec::new(),
        }
    }
}

impl ModelMappingConfig {
    pub fn normalized(mut self) -> Self {
        self.rules = self
            .rules
            .into_iter()
            .filter_map(ModelMappingRule::normalized)
            .collect();
        self
    }
}

/// Kiro payload guard 的大小裁剪触发模式。
///
/// `preemptive` 在 Kiro local path 按 `payloadGuardKiroMaxWeight`、
/// 在外部/Anthropic byte path 按 `payloadGuardMaxBytes`，发送上游前执行配置的
/// 内容整形和裁剪。`on_too_long` 首次请求只做协议修复；只有上游返回输入过长类
/// 错误后，才按对应口径裁剪并重试一次。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PayloadGuardMode {
    Preemptive,
    OnTooLong,
}

impl Default for PayloadGuardMode {
    fn default() -> Self {
        Self::OnTooLong
    }
}

/// 上游判定输入过长后的处理方式（对所有路由生效，与路由挂载的 usage 策略无关）。
///
/// - `client_compaction`（默认）：按 Claude Code 协议返回 `prompt is too long`，由客户端自动压缩后
///   重试；只有 Claude Code 自己的压缩请求仍按 payload guard 裁剪重试，保证压缩本身能完成。
/// - `trim_retry`：旧行为，所有请求都由服务端裁剪历史后重试。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PayloadTooLongHandling {
    #[default]
    ClientCompaction,
    TrimRetry,
}

/// 外部备用号池并发满时的处理模式。
///
/// `fail_fast` 保持历史行为：当前没有外部池并发槽时立即返回调度不可用。
/// `wait` 会进入外部池独立等待队列，直到拿到外部池槽位或超过配置等待时间。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolCapacityMode {
    FailFast,
    Wait,
}

impl Default for ExternalPoolCapacityMode {
    fn default() -> Self {
        Self::FailFast
    }
}

/// 外部池入口路由控制模式。
///
/// 默认 `allow_all` 保持历史行为。`allow_list` 只允许命中规则的入口进入外部池；
/// `deny_list` 则禁止命中规则的入口进入外部池，其它入口保持可用。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolRouteMode {
    #[default]
    AllowAll,
    AllowList,
    DenyList,
}

impl ExternalPoolRouteMode {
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

/// 外部池返回模型不可用时的冷却范围。
///
/// `model` 是默认值：只短暂避开当前外部池的当前模型，避免一个不支持模型把
/// 整个外部池冷却并把后续请求推入全局排队队列。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExternalPoolModelUnavailableCooldownMode {
    Disabled,
    #[default]
    Model,
    Pool,
}

/// 外部池流式响应处理模式。
///
/// `event_passthrough` 保持 SSE event 级透传，并会屏蔽上游流式错误事件中的
/// 内部细节。是否改写下游可见 usage 不由这里决定，而由单个外部池的
/// `usageProjectionMode` 决定：`pass_through` 原样返回上游 usage，
/// `current_path_policy` 按入口路径缓存策略整理 usage。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExternalPoolStreamResponseMode {
    #[serde(
        rename = "event_passthrough",
        alias = "event_passthrough_usage_rewrite",
        alias = "event_passthrough_capture"
    )]
    EventPassthrough,
}

impl Default for ExternalPoolStreamResponseMode {
    fn default() -> Self {
        Self::EventPassthrough
    }
}

impl ExternalPoolStreamResponseMode {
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

pub(crate) const MIN_LOCAL_RETRY_HANDOFF_AFTER_FAILURES: u32 = 1;
pub(crate) const MAX_LOCAL_RETRY_HANDOFF_AFTER_FAILURES: u32 = 32;

fn default_local_retry_handoff_after_failures() -> u32 {
    2
}

/// 外部备用号池全局策略配置。
///
/// 注意：因质量评分权重为 `f64`，本结构体只实现 `PartialEq` 不实现 `Eq`。
/// 既有的配置变更检测（`external_pool_policy_changed`）只依赖 `PartialEq`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPoolsConfig {
    #[serde(default)]
    pub external_pools_enabled: bool,
    #[serde(default = "default_external_pool_global_max_concurrent_requests")]
    pub external_pool_global_max_concurrent_requests: u32,
    #[serde(default = "default_external_pool_max_queued_requests")]
    pub external_pool_max_queued_requests: u32,
    /// 外部池估算输入 token 兼容字段。
    ///
    /// 历史版本曾用它在发送前拒绝外部池请求。当前外部池按本地凭证同款语义：
    /// 先按请求体处理配置发送，是否上下文超限以真实上游响应为准。
    #[serde(default = "default_external_pool_max_input_tokens")]
    pub external_pool_max_input_tokens: i32,
    #[serde(default)]
    pub external_pool_capacity_mode: ExternalPoolCapacityMode,
    #[serde(default = "default_external_pool_dispatch_max_wait_secs")]
    pub external_pool_dispatch_max_wait_secs: u64,
    #[serde(default = "default_external_pool_retry_max_attempts")]
    pub external_pool_retry_max_attempts: u32,
    /// 外部池之间故障转移时允许重试的 HTTP 状态码。
    ///
    /// 认证、配额、渠道禁用等错误默认也按临时抖动信号处理；该列表控制
    /// 普通 HTTP 错误是否继续消耗跨池重试预算。默认列表中的 500 作为
    /// 5xx 族兜底，覆盖 523/524/599 等未逐个枚举的上游临时错误；如果
    /// 运营侧显式只配置 502 等具体状态码，则按配置收窄。
    #[serde(default = "default_external_pool_retry_status_codes")]
    pub external_pool_retry_status_codes: Vec<u16>,
    /// 连接、DNS、超时等没有 HTTP 状态码的网络错误是否允许跨池重试。
    #[serde(default = "default_true")]
    pub external_pool_retry_on_network_error: bool,
    /// 成功状态码下返回错误信封、SSE 协议污染等协议错误是否允许跨池重试。
    #[serde(default = "default_true")]
    pub external_pool_retry_on_protocol_error: bool,
    #[serde(default = "default_external_pool_same_pool_retry_count")]
    pub external_pool_same_pool_retry_count: u32,
    #[serde(default = "default_external_pool_same_pool_retry_status_codes")]
    pub external_pool_same_pool_retry_status_codes: Vec<u16>,
    #[serde(default = "default_external_pool_same_pool_retry_delay_ms")]
    pub external_pool_same_pool_retry_delay_ms: u64,
    /// 外部池瞬态失败调度罚分。
    ///
    /// 每一个仍在 Redis 瞬态失败窗口内的失败 streak，都会临时增加池的
    /// 有效优先级。默认 20 可让优先级 1 的故障池在一次可重试失败后让位给
    /// 优先级 10/20 的健康池；填 0 会退回只按配置优先级和负载排序。
    #[serde(default = "default_external_pool_transient_failure_priority_penalty")]
    pub external_pool_transient_failure_priority_penalty: u32,
    /// 兼容字段：普通瞬态失败只产生短期调度罚分，不再升级为池级冷却。
    ///
    /// 保留该字段以兼容已有配置和 API；无论取值如何，池级冷却只由
    /// 明确的模型不可用、端点配置错误或自动禁用等极端状态触发。
    #[serde(default = "default_external_pool_transient_failure_cooldown_threshold")]
    pub external_pool_transient_failure_cooldown_threshold: u32,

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
    #[serde(default = "default_external_pool_quality_aware_scheduling_enabled")]
    pub external_pool_quality_aware_scheduling_enabled: bool,
    /// 质量 EWMA 平滑系数，有效窗口约为最近 `1/alpha` 个请求。
    #[serde(default = "default_external_pool_quality_ewma_alpha")]
    pub external_pool_quality_ewma_alpha: f64,
    /// 质量样本有效期；超过该时长无请求则质量数据过期并回到中性值。
    #[serde(default = "default_external_pool_quality_sample_ttl_secs")]
    pub external_pool_quality_sample_ttl_secs: u64,
    /// 参与质量评分所需的最少样本数；不足时按中性值处理，避免冷启动误判。
    #[serde(default = "default_external_pool_quality_min_samples")]
    pub external_pool_quality_min_samples: u64,
    /// 优先级权重（分数越低越优先）。
    #[serde(default = "default_external_pool_quality_priority_weight")]
    pub external_pool_quality_priority_weight: f64,
    /// 负载率权重。
    #[serde(default = "default_external_pool_quality_load_weight")]
    pub external_pool_quality_load_weight: f64,
    /// 失败率权重。
    ///
    /// 量级刻意显著高于延迟权重：报错是比"慢"严重得多的问题，
    /// 必须能压过首字延迟的倾向，但仍保持在同一个连续可比空间内。
    #[serde(default = "default_external_pool_quality_error_weight")]
    pub external_pool_quality_error_weight: f64,
    /// 相对首字延迟权重（以候选集中位数为 1.0 的相对值）。
    #[serde(default = "default_external_pool_quality_latency_weight")]
    pub external_pool_quality_latency_weight: f64,
    /// 临时避让权重。
    #[serde(default = "default_external_pool_quality_probation_weight")]
    pub external_pool_quality_probation_weight: f64,
    /// 候选池大小 K：在分数最优的 K 个候选里加权随机，避免惊群。
    #[serde(default = "default_external_pool_quality_top_k")]
    pub external_pool_quality_top_k: u32,
    /// 持续劣化判定窗口。
    #[serde(default = "default_external_pool_degrade_window_secs")]
    pub external_pool_degrade_window_secs: u64,
    /// 触发临时降级的失败率阈值。
    #[serde(default = "default_external_pool_degrade_error_rate_threshold")]
    pub external_pool_degrade_error_rate_threshold: f64,
    /// 临时降级时长。
    #[serde(default = "default_external_pool_degrade_probation_secs")]
    pub external_pool_degrade_probation_secs: u64,
    /// 连续劣化指数退避后的最长降级时长。
    #[serde(default = "default_external_pool_max_probation_secs")]
    pub external_pool_max_probation_secs: u64,
    /// 降级期保留的探测流量比例（百分比）。
    ///
    /// 这是"不是真冷却"的落地：被降级的账号仍保留少量真实流量，
    /// 否则它永远不会产生新样本来证明自己已经恢复。
    #[serde(default = "default_external_pool_probe_share_percent")]
    pub external_pool_probe_share_percent: u32,
    /// 恢复爬坡时长；降级到期后流量线性回升，避免瞬间重新打满。
    #[serde(default = "default_external_pool_recovery_ramp_secs")]
    pub external_pool_recovery_ramp_secs: u64,

    #[serde(default)]
    pub external_direct_policy_enabled: bool,
    #[serde(default)]
    pub direct_external_on_local_maintenance: bool,
    #[serde(default)]
    pub direct_external_model_rules: Vec<String>,
    #[serde(default)]
    pub direct_external_path_rules: Vec<String>,
    #[serde(default)]
    pub external_pool_route_mode: ExternalPoolRouteMode,
    #[serde(default)]
    pub external_pool_route_rules: Vec<String>,
    #[serde(default)]
    pub local_pool_route_mode: ExternalPoolRouteMode,
    #[serde(default)]
    pub local_pool_route_rules: Vec<String>,
    #[serde(default = "default_true")]
    pub fallback_on_local_capacity_exhausted: bool,
    /// Redis scheduler coordination is a local routing failure, so historical
    /// configs that omit this newer field retain the pre-v0.0.108 capacity
    /// fallback behavior. Operators can still explicitly disable it.
    #[serde(default = "default_true")]
    pub fallback_on_scheduler_redis_degraded: bool,
    #[serde(default = "default_true")]
    pub fallback_on_no_available_credentials: bool,
    #[serde(default = "default_true")]
    pub fallback_on_local_transient_exhausted: bool,
    #[serde(default)]
    pub fallback_on_unsupported_model: bool,
    #[serde(default = "default_true")]
    pub local_pool_preflight_enabled: bool,
    /// 连续瞬态失败后为健康外部池提前交接；首发调度不变。阈值钳制在 1–32。
    #[serde(default = "default_true")]
    pub local_retry_handoff_enabled: bool,
    #[serde(default = "default_local_retry_handoff_after_failures")]
    pub local_retry_handoff_after_failures: u32,
    #[serde(default = "default_true")]
    pub external_pool_local_rescue_enabled: bool,
    #[serde(default = "default_true")]
    pub external_pool_local_rescue_on_rate_limit: bool,
    #[serde(default = "default_true")]
    pub external_pool_local_rescue_on_timeout: bool,
    #[serde(default = "default_true")]
    pub external_pool_local_rescue_on_capacity: bool,
    #[serde(default = "default_external_pool_local_rescue_max_wait_secs")]
    pub external_pool_local_rescue_max_wait_secs: u64,
    /// 本地账号池风险保护（全池熔断），默认关闭：被风控的账号只禁用它自己，其余账号照常调度。
    /// 打开后只统计曾经成功过的账号被上游风控（暂停、封禁、锁定），同一账号在窗口内只计一次；
    /// 从未成功过的账号（新导入、预热中）被风控只禁用它自己。
    #[serde(default)]
    pub local_pool_circuit_enabled: bool,
    #[serde(default = "default_local_pool_circuit_window_secs")]
    pub local_pool_circuit_window_secs: u64,
    /// 兼容字段：旧版本按"失败次数"计数。现在每个账号在窗口内只计一次，所以该值只作为
    /// `local_pool_circuit_require_distinct_credentials` 的下限参与判断。
    #[serde(default = "default_local_pool_circuit_open_after_failures")]
    pub local_pool_circuit_open_after_failures: u32,
    /// 窗口内至少有多少个不同账号被风控才打开。
    #[serde(default = "default_local_pool_circuit_require_distinct_credentials")]
    pub local_pool_circuit_require_distinct_credentials: u32,
    /// 被风控的账号还需占"被风控账号 + 当前可调度账号"的这个百分比以上才打开，
    /// 避免大池子里几个账号出问题就挡住全部请求。0 表示只看账号数。
    #[serde(default = "default_local_pool_circuit_min_ratio_percent")]
    pub local_pool_circuit_min_ratio_percent: u32,
    #[serde(default = "default_local_pool_circuit_open_secs")]
    pub local_pool_circuit_open_secs: u64,
    /// 打开期满后进入半开状态，最多放行这么多个探测请求；探测成功即关闭，再次被风控就重新打开。
    #[serde(default = "default_local_pool_circuit_half_open_probes")]
    pub local_pool_circuit_half_open_probes: u32,
    #[serde(default)]
    pub external_pool_auto_disable_enabled: bool,
    #[serde(default = "default_true")]
    pub external_pool_auto_disable_on_auth_error: bool,
    #[serde(default = "default_true")]
    pub external_pool_auto_disable_on_security_lock: bool,
    #[serde(default)]
    pub external_pool_auto_disable_on_quota_exhausted: bool,
    #[serde(default)]
    pub external_pool_auto_disable_on_misconfigured_endpoint: bool,
    #[serde(default = "default_external_pool_auto_disable_failure_threshold")]
    pub external_pool_auto_disable_failure_threshold: u32,
    #[serde(default = "default_external_pool_auto_disable_window_secs")]
    pub external_pool_auto_disable_window_secs: u64,
    #[serde(default)]
    pub external_pool_auto_disable_duration_secs: u64,
    /// 外部池限流类错误的历史兼容冷却秒数。
    ///
    /// 当前普通上游错误默认只写短期健康降权，不写池级冷却；该值只在
    /// 严格临时不可调度或兼容诊断路径中作为时间提示。
    #[serde(default = "default_external_pool_rate_limit_cooldown_secs")]
    pub external_pool_rate_limit_cooldown_secs: u64,
    /// 外部池服务器错误的历史兼容冷却秒数。
    #[serde(default = "default_external_pool_server_error_cooldown_secs")]
    pub external_pool_server_error_cooldown_secs: u64,
    /// 外部池网络错误的历史兼容冷却秒数。
    #[serde(default = "default_external_pool_network_error_cooldown_secs")]
    pub external_pool_network_error_cooldown_secs: u64,
    /// 外部池协议错误的历史兼容冷却秒数。
    #[serde(default = "default_external_pool_protocol_error_cooldown_secs")]
    pub external_pool_protocol_error_cooldown_secs: u64,
    #[serde(default)]
    pub external_pool_model_unavailable_cooldown_mode: ExternalPoolModelUnavailableCooldownMode,
    #[serde(default = "default_external_pool_model_unavailable_cooldown_secs")]
    pub external_pool_model_unavailable_cooldown_secs: u64,
    #[serde(default = "default_external_pool_request_timeout_secs")]
    pub external_pool_request_timeout_secs: u64,
    #[serde(default)]
    pub external_pool_stream_request_timeout_secs: u64,
    #[serde(default = "default_external_pool_stream_idle_timeout_secs")]
    pub external_pool_stream_idle_timeout_secs: u64,
    /// 外部池流式响应首个语义输出（文本、tool_use、结束）的最长等待秒数，从发出请求算起。
    ///
    /// 超时且尚未向下游提交任何内容时，按首输出前失败处理并换池或回落本地；0 表示不限制。
    /// 现网 2026-10-21：同一外部池成功请求的总耗时 p95 为 107 秒，而失败请求在无输出状态下
    /// 中位等待 144–261 秒，客户端先放弃。默认 120 秒，覆盖正常长首字，同时远早于上述失败形态。
    #[serde(default = "default_external_pool_stream_first_output_timeout_secs")]
    pub external_pool_stream_first_output_timeout_secs: u64,
    /// 外部池流式响应在有效语义输出前出现 error/断流/idle 时是否允许换池恢复。
    ///
    /// 该开关只覆盖“尚未向下游提交有效内容”的安全窗口。单个外部池可以通过
    /// `preOutputStreamRetryMode` 覆盖为启用或禁用；默认继承全局值。
    #[serde(default = "default_external_pool_stream_pre_output_retry_enabled")]
    pub external_pool_stream_pre_output_retry_enabled: bool,
    #[serde(default = "default_true")]
    pub external_pool_auto_disable_on_channel_disabled: bool,
    #[serde(default = "default_external_pool_usage_projection_uplift_percent")]
    pub external_pool_usage_projection_uplift_percent: u32,
    #[serde(default = "default_true")]
    pub external_pool_usage_projection_cost_floor_enabled: bool,
    #[serde(default = "default_external_pool_usage_projection_cost_floor_margin_percent")]
    pub external_pool_usage_projection_cost_floor_margin_percent: u32,
    #[serde(default)]
    pub external_pool_usage_projection_output_uplift_min_tokens: i32,
    #[serde(default)]
    pub external_pool_usage_projection_output_uplift_percent: u32,
    #[serde(default)]
    pub external_pool_stream_response_mode: ExternalPoolStreamResponseMode,
    /// 外部池 usage 诊断文件记录。默认关闭，只用于生产临时排查上游原始
    /// usage/响应形状与本系统解析结果不一致的问题。
    #[serde(default)]
    pub external_pool_usage_debug_enabled: bool,
    #[serde(default = "default_external_pool_usage_debug_dir")]
    pub external_pool_usage_debug_dir: String,
    #[serde(default = "default_external_pool_usage_debug_max_body_bytes")]
    pub external_pool_usage_debug_max_body_bytes: u32,
    #[serde(default = "default_external_pool_usage_debug_max_files")]
    pub external_pool_usage_debug_max_files: u32,
    /// 外部池 wire/交互诊断文件记录。默认关闭，用于临时排查 Claude Code CLI
    /// 空回、流式终止、追问未进入上游请求、以及 downstream SSE 形状问题。
    #[serde(default)]
    pub external_pool_wire_debug_enabled: bool,
    #[serde(default = "default_external_pool_wire_debug_dir")]
    pub external_pool_wire_debug_dir: String,
    #[serde(default = "default_external_pool_wire_debug_max_body_bytes")]
    pub external_pool_wire_debug_max_body_bytes: u32,
    #[serde(default = "default_external_pool_wire_debug_max_files")]
    pub external_pool_wire_debug_max_files: u32,
}

impl Default for ExternalPoolsConfig {
    fn default() -> Self {
        Self {
            external_pools_enabled: false,
            external_pool_global_max_concurrent_requests:
                default_external_pool_global_max_concurrent_requests(),
            external_pool_max_queued_requests: default_external_pool_max_queued_requests(),
            external_pool_max_input_tokens: default_external_pool_max_input_tokens(),
            external_pool_capacity_mode: ExternalPoolCapacityMode::default(),
            external_pool_dispatch_max_wait_secs: default_external_pool_dispatch_max_wait_secs(),
            external_pool_retry_max_attempts: default_external_pool_retry_max_attempts(),
            external_pool_retry_status_codes: default_external_pool_retry_status_codes(),
            external_pool_retry_on_network_error: true,
            external_pool_retry_on_protocol_error: true,
            external_pool_same_pool_retry_count: default_external_pool_same_pool_retry_count(),
            external_pool_same_pool_retry_status_codes:
                default_external_pool_same_pool_retry_status_codes(),
            external_pool_same_pool_retry_delay_ms: default_external_pool_same_pool_retry_delay_ms(
            ),
            external_pool_transient_failure_priority_penalty:
                default_external_pool_transient_failure_priority_penalty(),
            external_pool_quality_aware_scheduling_enabled:
                default_external_pool_quality_aware_scheduling_enabled(),
            external_pool_quality_ewma_alpha: default_external_pool_quality_ewma_alpha(),
            external_pool_quality_sample_ttl_secs: default_external_pool_quality_sample_ttl_secs(),
            external_pool_quality_min_samples: default_external_pool_quality_min_samples(),
            external_pool_quality_priority_weight: default_external_pool_quality_priority_weight(),
            external_pool_quality_load_weight: default_external_pool_quality_load_weight(),
            external_pool_quality_error_weight: default_external_pool_quality_error_weight(),
            external_pool_quality_latency_weight: default_external_pool_quality_latency_weight(),
            external_pool_quality_probation_weight: default_external_pool_quality_probation_weight(
            ),
            external_pool_quality_top_k: default_external_pool_quality_top_k(),
            external_pool_degrade_window_secs: default_external_pool_degrade_window_secs(),
            external_pool_degrade_error_rate_threshold:
                default_external_pool_degrade_error_rate_threshold(),
            external_pool_degrade_probation_secs: default_external_pool_degrade_probation_secs(),
            external_pool_max_probation_secs: default_external_pool_max_probation_secs(),
            external_pool_probe_share_percent: default_external_pool_probe_share_percent(),
            external_pool_recovery_ramp_secs: default_external_pool_recovery_ramp_secs(),
            external_pool_transient_failure_cooldown_threshold:
                default_external_pool_transient_failure_cooldown_threshold(),
            external_direct_policy_enabled: false,
            direct_external_on_local_maintenance: false,
            direct_external_model_rules: Vec::new(),
            direct_external_path_rules: Vec::new(),
            external_pool_route_mode: ExternalPoolRouteMode::default(),
            external_pool_route_rules: Vec::new(),
            local_pool_route_mode: ExternalPoolRouteMode::default(),
            local_pool_route_rules: Vec::new(),
            fallback_on_local_capacity_exhausted: true,
            fallback_on_scheduler_redis_degraded: true,
            fallback_on_no_available_credentials: true,
            fallback_on_local_transient_exhausted: true,
            fallback_on_unsupported_model: false,
            local_pool_preflight_enabled: true,
            local_retry_handoff_enabled: true,
            local_retry_handoff_after_failures: default_local_retry_handoff_after_failures(),
            external_pool_local_rescue_enabled: true,
            external_pool_local_rescue_on_rate_limit: true,
            external_pool_local_rescue_on_timeout: true,
            external_pool_local_rescue_on_capacity: true,
            external_pool_local_rescue_max_wait_secs:
                default_external_pool_local_rescue_max_wait_secs(),
            local_pool_circuit_enabled: false,
            local_pool_circuit_window_secs: default_local_pool_circuit_window_secs(),
            local_pool_circuit_open_after_failures: default_local_pool_circuit_open_after_failures(
            ),
            local_pool_circuit_require_distinct_credentials:
                default_local_pool_circuit_require_distinct_credentials(),
            local_pool_circuit_open_secs: default_local_pool_circuit_open_secs(),
            local_pool_circuit_min_ratio_percent: default_local_pool_circuit_min_ratio_percent(),
            local_pool_circuit_half_open_probes: default_local_pool_circuit_half_open_probes(),
            external_pool_auto_disable_enabled: false,
            external_pool_auto_disable_on_auth_error: true,
            external_pool_auto_disable_on_security_lock: true,
            external_pool_auto_disable_on_quota_exhausted: false,
            external_pool_auto_disable_on_misconfigured_endpoint: false,
            external_pool_auto_disable_failure_threshold:
                default_external_pool_auto_disable_failure_threshold(),
            external_pool_auto_disable_window_secs: default_external_pool_auto_disable_window_secs(
            ),
            external_pool_auto_disable_duration_secs: 0,
            external_pool_rate_limit_cooldown_secs: default_external_pool_rate_limit_cooldown_secs(
            ),
            external_pool_server_error_cooldown_secs:
                default_external_pool_server_error_cooldown_secs(),
            external_pool_network_error_cooldown_secs:
                default_external_pool_network_error_cooldown_secs(),
            external_pool_protocol_error_cooldown_secs:
                default_external_pool_protocol_error_cooldown_secs(),
            external_pool_model_unavailable_cooldown_mode:
                ExternalPoolModelUnavailableCooldownMode::default(),
            external_pool_model_unavailable_cooldown_secs:
                default_external_pool_model_unavailable_cooldown_secs(),
            external_pool_request_timeout_secs: default_external_pool_request_timeout_secs(),
            external_pool_stream_request_timeout_secs: 0,
            external_pool_stream_idle_timeout_secs: default_external_pool_stream_idle_timeout_secs(
            ),
            external_pool_stream_first_output_timeout_secs:
                default_external_pool_stream_first_output_timeout_secs(),
            external_pool_stream_pre_output_retry_enabled:
                default_external_pool_stream_pre_output_retry_enabled(),
            external_pool_auto_disable_on_channel_disabled: true,
            external_pool_usage_projection_uplift_percent:
                default_external_pool_usage_projection_uplift_percent(),
            external_pool_usage_projection_cost_floor_enabled: true,
            external_pool_usage_projection_cost_floor_margin_percent:
                default_external_pool_usage_projection_cost_floor_margin_percent(),
            external_pool_usage_projection_output_uplift_min_tokens: 0,
            external_pool_usage_projection_output_uplift_percent: 0,
            external_pool_stream_response_mode: ExternalPoolStreamResponseMode::default(),
            external_pool_usage_debug_enabled: false,
            external_pool_usage_debug_dir: default_external_pool_usage_debug_dir(),
            external_pool_usage_debug_max_body_bytes:
                default_external_pool_usage_debug_max_body_bytes(),
            external_pool_usage_debug_max_files: default_external_pool_usage_debug_max_files(),
            external_pool_wire_debug_enabled: false,
            external_pool_wire_debug_dir: default_external_pool_wire_debug_dir(),
            external_pool_wire_debug_max_body_bytes:
                default_external_pool_wire_debug_max_body_bytes(),
            external_pool_wire_debug_max_files: default_external_pool_wire_debug_max_files(),
        }
    }
}

impl ExternalPoolsConfig {
    /// Return a finite external capacity wait even when a legacy or API client
    /// submits zero. Keeping this bound at runtime prevents a stale config from
    /// turning a local scheduler outage into an indefinitely queued request.
    pub fn effective_dispatch_max_wait_secs(&self) -> u64 {
        if self.external_pool_dispatch_max_wait_secs == 0 {
            default_external_pool_dispatch_max_wait_secs()
        } else {
            self.external_pool_dispatch_max_wait_secs
        }
    }

    pub fn external_pool_route_allowed(&self, endpoint: &str) -> bool {
        route_policy_allows(
            self.external_pool_route_mode,
            &self.external_pool_route_rules,
            endpoint,
        )
    }

    pub fn local_pool_route_allowed(&self, endpoint: &str) -> bool {
        route_policy_allows(
            self.local_pool_route_mode,
            &self.local_pool_route_rules,
            endpoint,
        )
    }

    pub fn same_pool_retry_status_codes(&self) -> BTreeSet<u16> {
        self.external_pool_same_pool_retry_status_codes
            .iter()
            .copied()
            .filter(|code| (100..=599).contains(code))
            .collect()
    }

    pub fn retry_status_codes(&self) -> BTreeSet<u16> {
        self.external_pool_retry_status_codes
            .iter()
            .copied()
            .filter(|code| (100..=599).contains(code))
            .collect()
    }
}

pub(crate) fn route_policy_allows(
    mode: ExternalPoolRouteMode,
    rules: &[String],
    endpoint: &str,
) -> bool {
    match mode {
        ExternalPoolRouteMode::AllowAll => true,
        ExternalPoolRouteMode::AllowList => {
            rules.iter().any(|rule| route_rule_matches(rule, endpoint))
        }
        ExternalPoolRouteMode::DenyList => {
            !rules.iter().any(|rule| route_rule_matches(rule, endpoint))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresConfig {
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default = "default_postgres_max_connections")]
    pub max_connections: u32,
    /// 独立 usage/dashboard/观测 PgSQL 连接池容量。
    ///
    /// 默认仍使用同一个 Postgres URL，但使用单独 sqlx pool，避免慢 usage 写入或
    /// dashboard 聚合耗尽凭据、运行配置与调度关键路径使用的主业务连接池。
    #[serde(default = "default_postgres_usage_max_connections")]
    pub usage_max_connections: u32,
    #[serde(default = "default_true")]
    pub migrate_on_start: bool,
    #[serde(default)]
    pub compress_usage_rollups_on_start: bool,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            url: None,
            max_connections: default_postgres_max_connections(),
            usage_max_connections: default_postgres_usage_max_connections(),
            migrate_on_start: true,
            compress_usage_rollups_on_start: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisConfig {
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default = "default_redis_key_prefix")]
    pub key_prefix: String,
}

impl RedisConfig {
    fn configured_url(&self) -> Option<&str> {
        self.url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RedisAuthorityKey {
    Network { host: String, port: u16 },
    UnixSocket(String),
}

fn normalized_redis_authority_host(host: &str) -> String {
    match host.trim_matches(['[', ']']).to_ascii_lowercase().as_str() {
        "localhost" | "127.0.0.1" | "::1" => "<loopback>".to_string(),
        host => host.to_string(),
    }
}

fn redis_authority_key(value: &str) -> Result<RedisAuthorityKey, String> {
    let parsed = url::Url::parse(value).map_err(|_| {
        "Redis URL must be an absolute redis://, rediss://, or socket URL".to_string()
    })?;
    if !matches!(parsed.scheme(), "redis" | "rediss" | "redis+unix" | "unix") {
        return Err(format!(
            "Redis URL must use redis://, rediss://, redis+unix://, or unix:// (got {})",
            parsed.scheme()
        ));
    }
    if let Some(host) = parsed.host_str() {
        let port = parsed.port().unwrap_or(6379);
        return Ok(RedisAuthorityKey::Network {
            host: normalized_redis_authority_host(host),
            port,
        });
    }

    let path = parsed.path().trim();
    if path.is_empty() || path == "/" {
        return Err("Redis URL does not identify a network authority or socket path".to_string());
    }
    let canonical = std::fs::canonicalize(path)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string());
    Ok(RedisAuthorityKey::UnixSocket(canonical))
}

impl Default for RedisConfig {
    fn default() -> Self {
        Self {
            url: None,
            key_prefix: default_redis_key_prefix(),
        }
    }
}

fn default_observability_redis_config() -> RedisConfig {
    RedisConfig {
        url: None,
        key_prefix: default_observability_redis_key_prefix(),
    }
}

const MAX_REQUEST_API_KEY_RPM: u32 = 1_000_000;
const MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS: u32 = 10_000;
const MAX_REQUEST_API_KEY_QUEUED_REQUESTS: u32 = 100_000;
const MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS: u64 = 300_000;

/// Optional per-client admission override for a managed request API Key.
///
/// The secret is intentionally kept in the same runtime configuration surface
/// as the legacy `apiKey`/`apiKeys` fields. Existing deployments therefore do
/// not need a migration step: a policy is only applied when its key is present
/// in this list, while all legacy keys continue to use `requestAdmission`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RequestApiKeyPolicy {
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub request_admission: Option<RequestAdmissionConfig>,
    /// Usage caps (billed amount, credits, tokens) per period; empty means unlimited.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage_limits: Vec<crate::anthropic::request_key_limits::KeyUsageLimit>,
    /// Explicitly trusted internal probe identities are exempt from content
    /// refusal usage surcharges. Never infer this from request contents.
    #[serde(default, skip_serializing_if = "is_false")]
    pub trusted_internal_probe: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl RequestApiKeyPolicy {
    pub fn normalized(mut self) -> Option<Self> {
        self.api_key = self.api_key.trim().to_string();
        if self.api_key.is_empty() {
            return None;
        }
        self.name = self.name.trim().chars().take(80).collect();
        self.request_admission = self
            .request_admission
            .map(RequestAdmissionConfig::normalized);
        Some(self)
    }
}

fn default_request_api_key_rpm() -> u32 {
    300
}

fn default_request_api_key_max_concurrent_requests() -> u32 {
    32
}

fn default_request_api_key_max_queued_requests() -> u32 {
    64
}

fn default_request_api_key_queue_timeout_ms() -> u64 {
    1_000
}

/// 每个实例、每个已认证下游请求 API Key 的本地 admission 配置。
///
/// 该状态不跨实例聚合；部署 N 个实例时，同一 Key 的总准入上限最多可近似放大为 N 倍。
///
/// 这是单实例硬限制，不经过 Redis。多实例部署的总上限等于各实例上限之和。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RequestAdmissionConfig {
    /// 每个实例内，每个请求 API Key 每分钟最多进入多少个 `/messages` 请求。0 表示禁用 RPM 限制。
    #[serde(default = "default_request_api_key_rpm")]
    pub rpm: u32,
    /// 每个实例内，每个请求 API Key 最多同时持有多少个 `/messages` response body。0 表示禁用并发限制。
    #[serde(default = "default_request_api_key_max_concurrent_requests")]
    pub max_concurrent_requests: u32,
    /// 并发占满时，每个实例内每个请求 API Key 最多排队多少个请求。0 表示禁用排队并立即返回 429。
    #[serde(default = "default_request_api_key_max_queued_requests")]
    pub max_queued_requests: u32,
    /// 排队最长等待毫秒数。0 表示禁用排队并立即返回 429。
    #[serde(default = "default_request_api_key_queue_timeout_ms")]
    pub queue_timeout_ms: u64,
}

impl Default for RequestAdmissionConfig {
    fn default() -> Self {
        Self {
            rpm: default_request_api_key_rpm(),
            max_concurrent_requests: default_request_api_key_max_concurrent_requests(),
            max_queued_requests: default_request_api_key_max_queued_requests(),
            queue_timeout_ms: default_request_api_key_queue_timeout_ms(),
        }
    }
}

impl RequestAdmissionConfig {
    #[cfg(test)]
    pub fn disabled() -> Self {
        Self {
            rpm: 0,
            max_concurrent_requests: 0,
            max_queued_requests: 0,
            queue_timeout_ms: 0,
        }
    }

    pub fn normalized(self) -> Self {
        let mut normalized = Self {
            rpm: self.rpm.min(MAX_REQUEST_API_KEY_RPM),
            max_concurrent_requests: self
                .max_concurrent_requests
                .min(MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS),
            max_queued_requests: self
                .max_queued_requests
                .min(MAX_REQUEST_API_KEY_QUEUED_REQUESTS),
            queue_timeout_ms: self
                .queue_timeout_ms
                .min(MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS),
        };
        if normalized.max_concurrent_requests == 0
            || normalized.max_queued_requests == 0
            || normalized.queue_timeout_ms == 0
        {
            normalized.max_queued_requests = 0;
            normalized.queue_timeout_ms = 0;
        }
        normalized
    }

    pub fn validate(self) -> Result<(), String> {
        if self.rpm > MAX_REQUEST_API_KEY_RPM {
            return Err(format!(
                "requestAdmission.rpm 不能大于 {MAX_REQUEST_API_KEY_RPM}"
            ));
        }
        if self.max_concurrent_requests > MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS {
            return Err(format!(
                "requestAdmission.maxConcurrentRequests 不能大于 {MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS}"
            ));
        }
        if self.max_queued_requests > MAX_REQUEST_API_KEY_QUEUED_REQUESTS {
            return Err(format!(
                "requestAdmission.maxQueuedRequests 不能大于 {MAX_REQUEST_API_KEY_QUEUED_REQUESTS}"
            ));
        }
        if self.queue_timeout_ms > MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS {
            return Err(format!(
                "requestAdmission.queueTimeoutMs 不能大于 {MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS}"
            ));
        }
        Ok(())
    }

    pub fn enabled(self) -> bool {
        // Queue settings only shape concurrency waiting; they are not an
        // independent admission limit and are canonicalized away when unused.
        self.rpm > 0 || self.max_concurrent_requests > 0
    }
}

fn deserialize_default_on_null<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// How the public read-only pool page shows Free accounts. The page only; nothing else reads it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PublicPoolFreeAccounts {
    /// Shown as Kiro Power.
    #[default]
    Power,
    /// Shown as Kiro Pro Max.
    ProMax,
    /// Shown as Kiro Pro+.
    ProPlus,
    /// Left out of the page and its counts.
    Hide,
}

/// RPM/并发抖动带配置（实验项，默认关闭）。
///
/// `factor` 是抖动带宽占配置值的比例：每个凭据从其 id 确定性派生一个
/// `-1.0..=1.0` 的偏移，生效值 = `round(配置值 × (1 + 偏移 × factor))`。
/// `0` 值语义保持：配置值为 0（不限制）时抖动后仍为 0，非 0 值抖动后至少为 1。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SchedulingJitterConfig {
    #[serde(default)]
    pub enabled: bool,
    /// 抖动带宽比例，0.0..=1.0，实际使用时钳制。默认 0.1（±10%）。
    #[serde(default = "default_scheduling_jitter_factor")]
    pub factor: f64,
}

impl Default for SchedulingJitterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            factor: default_scheduling_jitter_factor(),
        }
    }
}

impl SchedulingJitterConfig {
    /// 返回实际生效的抖动带参数；关闭或 `factor <= 0` 时返回 `None`
    /// （调用方对 `None` 走原路径，行为与未加抖动逐字节一致）。
    pub fn band(&self) -> Option<Self> {
        (self.enabled && self.factor > 0.0).then_some(*self)
    }

    /// 钳制后的抖动带宽比例。
    pub fn clamped_factor(&self) -> f64 {
        self.factor.clamp(0.0, 1.0)
    }
}

/// 舰队级风控熔断配置（1h 滑窗防连坐，实验项，默认关闭）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FleetRiskBreakerConfig {
    #[serde(default)]
    pub enabled: bool,
    /// 事故滑动窗口长度（秒）。默认 3600。
    #[serde(default = "default_fleet_risk_breaker_window_secs")]
    pub window_secs: u64,
    /// 阈值下限。阈值 = max(minIncidents, 账号数 / accountDivisor)，默认 5。
    #[serde(default = "default_fleet_risk_breaker_min_incidents")]
    pub min_incidents: u32,
    /// 阈值随账号数增长的比例分母，默认 10（即账号数的 1/10）。
    #[serde(default = "default_fleet_risk_breaker_account_divisor")]
    pub account_divisor: u32,
}

impl Default for FleetRiskBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            window_secs: default_fleet_risk_breaker_window_secs(),
            min_incidents: default_fleet_risk_breaker_min_incidents(),
            account_divisor: default_fleet_risk_breaker_account_divisor(),
        }
    }
}

impl FleetRiskBreakerConfig {
    /// 给定账号池规模时的触发阈值：`max(min_incidents, 账号数 / account_divisor)`，
    /// 结果至少为 1。
    pub fn threshold_for(&self, account_count: usize) -> usize {
        let divisor = self.account_divisor.max(1) as usize;
        let floor = self.min_incidents.max(1) as usize;
        floor.max(account_count / divisor)
    }
}

/// vm 二期：真 kiro-cli 进程槽位配置（总开关默认关闭）。
///
/// 关闭时编排器不启动、不写槽位表、Anthropic 请求不经过槽位分支，现有直连域行为不变。
/// 打开后：导入 OAuth/JSON 凭据自动铸造 ksk_ key 并（可选）自动开槽；每账号一个容器槽位，
/// 网关经 UDS 总线驱动容器内官方 kiro-cli（ACP 常驻或 one-shot chat）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotsConfig {
    /// 总开关（默认 false）。
    #[serde(default)]
    pub enabled: bool,
    /// Docker daemon Unix socket（Linux 宿主机）。
    #[serde(default = "default_slots_docker_socket")]
    pub docker_socket: String,
    /// 网关与槽位容器共享的 UDS 目录（宿主路径，容器内挂到 /run/kiro-slot）。
    #[serde(default = "default_slots_socket_dir")]
    pub socket_dir: String,
    /// 每槽位状态卷根目录（宿主路径，容器内挂到 /var/lib/kiro-slot）。
    #[serde(default = "default_slots_state_dir")]
    pub state_dir: String,
    /// 槽位镜像仓库（默认 ghcr 上的 kiro-slot-base）。
    #[serde(default = "default_slots_image_repo")]
    pub image_repo: String,
    /// 槽位镜像 tag（通常等于 kiro-cli 版本或发布版本）。
    #[serde(default = "default_slots_image_tag")]
    pub image_tag: String,
    /// 容器内 kiro-cli 版本 pin（用于 L2 版本比对与快照清单）。
    #[serde(default = "default_slots_kiro_cli_version")]
    pub kiro_cli_version: String,
    /// 槽位 daemon 引擎：`acp`（默认，常驻 ACP 桥）或 `chat`（one-shot 兜底）。
    #[serde(default = "default_slots_daemon_engine")]
    pub daemon_engine: String,
    /// 画像派生 pepper（安装级密钥；缺省时读取环境变量 KIRO_SLOT_PROFILE_PEPPER，
    /// 都没有时使用内置默认值——生产建议显式配置）。
    #[serde(default)]
    pub profile_pepper: Option<String>,
    /// 导入 OAuth/JSON 凭据后自动铸造 ksk_ key（默认 true，仅在 slots.enabled 时生效）。
    #[serde(default = "default_slots_true")]
    pub auto_mint_api_key: bool,
    /// 导入成功后自动开槽（默认 true，仅在 slots.enabled 时生效）。
    #[serde(default = "default_slots_true")]
    pub auto_provision_on_import: bool,
    /// 启动/周期 reconcile 时为所有尚无槽位的凭据自动开槽（默认 false，显式开启）。
    #[serde(default)]
    pub auto_provision_existing: bool,
    /// 自动铸造的 ksk_ key 名称前缀（最终名称 `<prefix>-<credential_id>`）。
    #[serde(default = "default_slots_key_label")]
    pub key_label: String,
    /// 最大槽位数（0 表示不限制）。
    #[serde(default = "default_slots_max_slots")]
    pub max_slots: usize,
    /// 健康探测周期（秒）。
    #[serde(default = "default_slots_health_interval_secs")]
    pub health_interval_secs: u64,
    /// 连续健康探测失败阈值。
    #[serde(default = "default_slots_health_failure_threshold")]
    pub health_failure_threshold: u32,
    /// reconcile 周期（秒）。
    #[serde(default = "default_slots_reconcile_interval_secs")]
    pub reconcile_interval_secs: u64,
    /// management 启动扇出限速（每秒最多启动/铸造数）。
    #[serde(default = "default_slots_start_burst_limit")]
    pub start_burst_limit: u32,
    /// 单次槽位请求超时（秒）。
    #[serde(default = "default_slots_request_timeout_secs")]
    pub request_timeout_secs: u64,
    /// 单槽并发上限（默认 1）。
    #[serde(default = "default_slots_max_concurrent_per_slot")]
    pub max_concurrent_per_slot: u32,
    /// 是否要求槽位必须绑定出口代理（fail-closed，默认 true：未绑代理不可调度）。
    #[serde(default = "default_slots_true")]
    pub require_egress_proxy: bool,
    /// 每槽内存上限（MiB，可选）。
    #[serde(default)]
    pub slot_memory_mb: Option<u64>,
    /// 每槽独立网络名前缀（实际网络名 `<prefix>-<credential_id>`）。
    #[serde(default = "default_slots_network_prefix")]
    pub network_prefix: String,
    /// 槽位网络自动分配 /24 子网所用的私有 IPv4 地址池（默认 10.64.0.0/10）。
    #[serde(default = "default_slots_network_pool")]
    pub network_pool: String,
    /// 会话粘性 TTL（秒，默认 6h）。
    #[serde(default = "default_slots_session_ttl_secs")]
    pub session_ttl_secs: u64,
    /// ksk_ key 计划轮换周期（天；0 表示不自动轮换，保留手动轮换入口）。
    #[serde(default = "default_slots_key_rotation_days")]
    pub key_rotation_days: u64,
}

impl Default for SlotsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            docker_socket: default_slots_docker_socket(),
            socket_dir: default_slots_socket_dir(),
            state_dir: default_slots_state_dir(),
            image_repo: default_slots_image_repo(),
            image_tag: default_slots_image_tag(),
            kiro_cli_version: default_slots_kiro_cli_version(),
            daemon_engine: default_slots_daemon_engine(),
            profile_pepper: None,
            auto_mint_api_key: true,
            auto_provision_on_import: true,
            auto_provision_existing: false,
            key_label: default_slots_key_label(),
            max_slots: default_slots_max_slots(),
            health_interval_secs: default_slots_health_interval_secs(),
            health_failure_threshold: default_slots_health_failure_threshold(),
            reconcile_interval_secs: default_slots_reconcile_interval_secs(),
            start_burst_limit: default_slots_start_burst_limit(),
            request_timeout_secs: default_slots_request_timeout_secs(),
            max_concurrent_per_slot: default_slots_max_concurrent_per_slot(),
            require_egress_proxy: true,
            slot_memory_mb: None,
            network_prefix: default_slots_network_prefix(),
            network_pool: default_slots_network_pool(),
            session_ttl_secs: default_slots_session_ttl_secs(),
            key_rotation_days: default_slots_key_rotation_days(),
        }
    }
}

impl SlotsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.daemon_engine.trim(), "acp" | "chat") {
            return Err(format!(
                "slots.daemonEngine 只支持 acp 或 chat，当前值: {}",
                self.daemon_engine
            ));
        }
        if self.docker_socket.trim().is_empty() {
            return Err("slots.dockerSocket 不能为空".to_string());
        }
        if self.socket_dir.trim().is_empty() || self.state_dir.trim().is_empty() {
            return Err("slots.socketDir / slots.stateDir 不能为空".to_string());
        }
        if self.image_repo.trim().is_empty() || self.image_tag.trim().is_empty() {
            return Err("slots.imageRepo / slots.imageTag 不能为空".to_string());
        }
        if self.max_concurrent_per_slot == 0 {
            return Err("slots.maxConcurrentPerSlot 必须 >= 1".to_string());
        }
        if self.request_timeout_secs == 0 {
            return Err("slots.requestTimeoutSecs 必须 >= 1".to_string());
        }
        if !is_valid_slots_network_pool(&self.network_pool) {
            return Err(format!(
                "slots.networkPool 必须是前缀长度 8..=24 的 IPv4 CIDR，当前值: {}",
                self.network_pool
            ));
        }
        Ok(())
    }

    pub fn effective_image(&self) -> String {
        format!("{}:{}", self.image_repo.trim(), self.image_tag.trim())
    }
}

/// KNA 应用配置
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    /// Runtime config migration marker persisted in PgSQL.
    ///
    /// File configs loaded through `Config::load` are treated as current so
    /// explicit operator choices are not rewritten as legacy defaults.
    #[serde(default)]
    pub runtime_config_migration_version: u32,

    /// PgSQL 配置。服务启动必须可连接；首次启动可从配置文件 bootstrap 运行配置和凭据。
    #[serde(default)]
    pub postgres: PostgresConfig,

    /// Redis 配置。用于运行时缓存、锁和后续跨实例调度状态。
    #[serde(default)]
    pub redis: RedisConfig,

    /// Optional Redis fault domain for usage summaries, statistics, Admin caches, and cleanup.
    ///
    /// This endpoint must not resolve to the same Redis network authority as `redis`: logical
    /// databases and key prefixes still share one Redis event loop and do not isolate scheduler
    /// latency from observability work. When omitted, observability remains PostgreSQL/local-only
    /// and must never fall back to the business Redis.
    #[serde(default = "default_observability_redis_config")]
    pub observability_redis: RedisConfig,

    #[serde(default = "default_host")]
    pub host: String,

    #[serde(default = "default_port")]
    pub port: u16,

    #[serde(default = "default_region")]
    pub region: String,

    /// Auth Region（用于 Token 刷新），未配置时回退到 region
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_region: Option<String>,

    /// API Region（用于 API 请求），未配置时回退到 region
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_region: Option<String>,

    #[serde(default = "default_kiro_version")]
    pub kiro_version: String,

    #[serde(skip)]
    kiro_version_request_snapshot: Option<String>,

    /// 是否自动检查 Kiro 客户端版本号（默认关闭）。
    ///
    /// 打开后，后台每 12 小时从官方发布元数据读取 candidate；candidate 只有在管理员显式
    /// apply/pin 后才会用于上游请求头。关闭检查不会回退已经应用或固定的 active 版本。
    #[serde(default)]
    pub kiro_version_auto_sync_enabled: bool,

    /// Set by the one-time runtime config migration when the legacy auto-sync behavior was
    /// enabled. Startup transfers it to `kiro_version_state` and clears it.
    #[serde(default)]
    kiro_version_legacy_auto_sync_migration: bool,

    /// IDE 端点的对话和联网搜索请求是否改走新版 Kiro 域名 `runtime.{region}.kiro.dev`（默认关闭，
    /// 走 `q.{region}.amazonaws.com`）。只换地址，请求头仍是 IDE 那一套；模型列表、用量查询、
    /// token 刷新不受影响。命令行端点本来就走新域名。
    ///
    /// 2026-10-30 用 FREE 账号实测：同一批账号走旧域名正常，打开后对话请求每次都被新域名以 429
    /// 拒绝（命令行端点走新域名正常），所以生产上不要打开，除非先用自己的账号验证过。
    #[serde(default)]
    pub kiro_runtime_domain_enabled: bool,

    #[serde(default)]
    pub machine_id: Option<String>,

    /// 是否允许全局 `machineId` 作为账号身份的兼容 fallback。
    ///
    /// 默认关闭。账号存在 refreshToken、API key 或稳定凭据 ID 时，系统始终
    /// 优先生成账号级 machineId，避免多账号共享同一个全局设备身份。只有需要
    /// 兼容旧版单账号行为时才应显式打开。
    #[serde(default)]
    pub global_machine_id_fallback_enabled: bool,

    #[serde(default)]
    pub api_key: Option<String>,

    /// 额外的客户端调用 API Key。
    ///
    /// `apiKey` 保留为历史主 Key；运行时实际允许的调用 Key 为
    /// `apiKey + apiKeys` 规范化后的集合。
    #[serde(default)]
    pub api_keys: Vec<String>,

    #[serde(default = "default_system_version")]
    pub system_version: String,

    #[serde(default = "default_node_version")]
    pub node_version: String,

    /// 凭据级客户端画像自洽校验（默认关闭）。
    ///
    /// 打开后，凭据级 `kiroVersion` / `systemVersion` 覆盖在进入请求组装前先做自洽规则
    /// 校验：IDE 版本必须在已核实的 streaming SDK 配对表里；系统版本串必须是
    /// `<OS>#<OS 版本>` 的合法形态。校验失败的覆盖项回退全局值并记录一次警告日志。
    /// 关闭时不做任何校验，保持原有行为。
    #[serde(default)]
    pub profile_self_consistency_enabled: bool,

    #[serde(default = "default_tls_backend")]
    pub tls_backend: TlsBackend,

    /// 外部 count_tokens API 地址（可选）
    #[serde(default)]
    pub count_tokens_api_url: Option<String>,

    /// count_tokens API 密钥（可选）
    #[serde(default)]
    pub count_tokens_api_key: Option<String>,

    /// count_tokens API 认证类型（可选，"x-api-key" 或 "bearer"，默认 "x-api-key"）
    #[serde(default = "default_count_tokens_auth_type")]
    pub count_tokens_auth_type: String,

    /// HTTP 代理地址（可选）
    /// 支持格式: http://host:port, https://host:port, socks5://host:port, socks5h://host:port
    #[serde(default)]
    pub proxy_url: Option<String>,

    /// 代理认证用户名（可选）
    #[serde(default)]
    pub proxy_username: Option<String>,

    /// 代理认证密码（可选）
    #[serde(default)]
    pub proxy_password: Option<String>,

    /// Admin API 密钥（可选，启用 Admin API 功能）
    #[serde(default)]
    pub admin_api_key: Option<String>,

    /// 已认证请求 API Key 的单实例 `/messages` admission 控制。
    ///
    /// 缺少整个字段的旧配置采用保守默认值；RPM 与并发均为 0 时关闭准入限制。
    /// Queue 只修饰并发等待，无独立 enabled 语义，并在无效组合中规范化为 0/0。
    #[serde(default, deserialize_with = "deserialize_default_on_null")]
    pub request_admission: RequestAdmissionConfig,

    /// Managed request API Keys. This is additive to the legacy `apiKey` and
    /// `apiKeys` fields; legacy keys remain valid and inherit the global
    /// `requestAdmission` policy unless an override is explicitly present.
    #[serde(default)]
    pub request_api_key_policies: Vec<RequestApiKeyPolicy>,

    /// 单凭据目标请求速率（RPM）。
    ///
    /// `None` 或 `0` 表示禁用本地凭据级限速；`>0` 会按每个凭据计算最小请求间隔，
    /// 并在调度时优先分流到其他可用凭据。
    #[serde(default = "default_credential_rpm")]
    pub credential_rpm: Option<u32>,

    /// 单凭据最大并发请求数。
    ///
    /// `0` 表示不限制；`>0` 时，同一凭据同时在处理的请求达到上限后，
    /// 新请求会优先调度到其他可用凭据。
    #[serde(default = "default_credential_max_concurrent_requests")]
    pub credential_max_concurrent_requests: u32,

    /// RPM/并发抖动带（实验项，默认关闭）。
    ///
    /// 打开后，每个凭据生效的 `credentialRpm` 与 `credentialMaxConcurrentRequests`
    /// 会在配置值上叠加一个由凭据 id 确定性派生的抖动带（±`factor`），用于打散
    /// "全池使用同一组精确限流值" 的集群特征。抖动只改调度侧生效值，不回写凭据配置；
    /// 同一凭据跨重启得到同一带宽偏移，多实例部署一致。
    #[serde(default)]
    pub scheduling_jitter: SchedulingJitterConfig,

    /// 管理端强制刷新账号信息时，对 Kiro 上游请求的最大并发数。
    ///
    /// 该限制独立于推理调度使用的 `credential_max_concurrent_requests`：
    /// 刷新操作会逐账号调用 Kiro `getUsageLimits`，因此必须使用保守的固定上限。
    #[serde(default = "default_credential_info_refresh_concurrency")]
    pub credential_info_refresh_concurrency: u32,

    /// 每个 Kiro 积分的真实成本（美元），由运营按套餐价折算填写。
    ///
    /// 只用于管理端总览把本地积分换算成成本、与外部池成本放到同一口径；
    /// 不参与调度和计费。未配置时总览不展示全局毛利。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kiro_credit_unit_price_usd: Option<f64>,

    /// 上游瞬态错误没有 Retry-After 时，对单个凭据设置的临时冷却秒数。
    #[serde(default = "default_credential_transient_cooldown_secs")]
    pub credential_transient_cooldown_secs: u64,

    /// 上游 429 没有 Retry-After 时的基础冷却秒数。
    #[serde(default = "default_credential_rate_limit_cooldown_secs")]
    pub credential_rate_limit_cooldown_secs: u64,

    /// 上游 5xx/408 等服务器瞬态错误的基础冷却秒数。
    #[serde(default = "default_credential_server_error_cooldown_secs")]
    pub credential_server_error_cooldown_secs: u64,

    /// 网络发送错误的基础冷却秒数。
    #[serde(default = "default_credential_network_error_cooldown_secs")]
    pub credential_network_error_cooldown_secs: u64,

    /// 流式读取/idle timeout 错误的基础冷却秒数。
    #[serde(default = "default_credential_stream_error_cooldown_secs")]
    pub credential_stream_error_cooldown_secs: u64,

    /// 空回是否让账号进入冷却（默认关闭）。
    ///
    /// 空回指上游返回 200 但没有任何正文、思考或工具输出：只有用量统计事件、流里一帧都没有、
    /// 或非流式响应体为空。关闭时账号不冷却、不记会话失败，只在当次请求内排除并换号；
    /// 开启时按 `credential_stream_error_cooldown_secs` 冷却，并记会话失败。
    #[serde(default)]
    pub credential_empty_turn_cooldown_enabled: bool,

    #[serde(default)]
    pub refusal_protection: crate::kiro::token_manager::RefusalProtectionConfig,

    /// 上游故障是否让账号进入冷却（默认关闭）。
    ///
    /// 上游故障指换任何账号都可能遇到、与账号本身无关的错误：上游 5xx、上游在响应里发出的
    /// 异常/错误事件、EventStream 解码或读取失败、网络发送失败。关闭时账号不冷却、不记会话失败，
    /// 只在当次请求内排除并换号；开启时按各自的冷却秒数冷却（0.0.225 及之前的行为）。
    /// 限流、鉴权、额度、风控等账号问题不受这个开关影响，照常冷却。
    #[serde(default)]
    pub credential_upstream_failure_cooldown_enabled: bool,

    /// 是否启用按模型的账号劣化分（默认开启）。
    ///
    /// 劣化分累积「与账号相关但不值得冷却」的失败（上游 200 但空轮次、流被截断等），
    /// 达到 `credential_degrade_suspend_score` 后该账号在调度中被暂时摘除，流量自然
    /// 溢出到同档位或其他档位的健康账号。摘除不改变账号配置、不写 Redis，成功会衰减分数，
    /// 到期或衰减后自动恢复；被摘除账号仍保留少量探测流量。
    ///
    /// 没有一个健康候选时会全部放行，因此摘除本身不会造成排队。
    #[serde(default = "default_credential_degrade_enabled")]
    pub credential_degrade_enabled: bool,

    /// 空回（上游 200 但整条响应没有任何内容，换号重试用尽）对外返回的 HTTP 状态码。
    ///
    /// 只允许 502 / 503 / 529，其它值按 502 处理。默认 502：下游网关（如 sub2api）收到 529
    /// 通常会把账号标成过载、暂停调度。流式请求在首个输出前失败同样使用该状态码；
    /// 已经开始输出后才失败的，流内 error 事件的 type 随之变化（529→overloaded_error）。
    #[serde(default = "default_empty_turn_error_status_code")]
    pub empty_turn_error_status_code: u16,

    #[serde(default = "crate::model::empty_response::legacy_empty_response_policy")]
    pub empty_response_policy: crate::model::empty_response::EmptyResponsePolicy,

    /// 空回换号重试之间的等待方式：none（不等待）、fixed（固定间隔）、exponential（指数递增）。
    #[serde(default = "default_empty_turn_retry_backoff_mode")]
    pub empty_turn_retry_backoff_mode: String,

    /// 空回重试的首次等待毫秒数（0~10000）。
    #[serde(default = "default_empty_turn_retry_base_delay_ms")]
    pub empty_turn_retry_base_delay_ms: u64,

    /// 指数模式下空回重试等待的上限毫秒数（0~30000）。
    #[serde(default = "default_empty_turn_retry_max_delay_ms")]
    pub empty_turn_retry_max_delay_ms: u64,

    /// 空回重试等待的随机抖动比例（0~100），避免一批请求同时打到上游。
    #[serde(default = "default_empty_turn_retry_jitter_percent")]
    pub empty_turn_retry_jitter_percent: u32,

    /// 劣化分摘除阈值；<= 0 时视为关闭摘除。
    #[serde(default = "default_credential_degrade_suspend_score")]
    pub credential_degrade_suspend_score: f64,

    /// 劣化分的半衰期秒数：没有新样本时分数按此半衰期惰性衰减。
    #[serde(default = "default_credential_degrade_half_life_secs")]
    pub credential_degrade_half_life_secs: u64,

    /// 恢复比例：劣化分必须降到 `阈值 × 该比例` 以下才解除摘除（0~1）。
    ///
    /// 摘除和恢复用两条不同的线构成滞回带。若两者相等，一次成功就把分数减半、
    /// 账号立刻回到最高档吃满流量、再立刻失败被摘除，形成高频抖动。
    /// 0.4 意味着 6.0 分要降到 2.4 以下才恢复（两次成功或约两个半衰期）。
    #[serde(default = "default_credential_degrade_resume_ratio")]
    pub credential_degrade_resume_ratio: f64,

    /// 每次成功把劣化分乘以该系数（0~1），用于「恢复慢于劣化」。
    #[serde(default = "default_credential_degrade_success_decay")]
    pub credential_degrade_success_decay: f64,

    /// 被摘除账号的探测流量比例（百分比，0~100）。
    ///
    /// 必须大于 0，否则被摘除的账号接不到请求、永远拿不到成功样本，也就永远无法恢复。
    #[serde(default = "default_credential_degrade_probe_percent")]
    pub credential_degrade_probe_percent: u32,

    /// 一次空轮次（上游 200 但没有任何正文）累积的劣化分权重。
    #[serde(default = "default_credential_degrade_empty_turn_weight")]
    pub credential_degrade_empty_turn_weight: f64,

    /// 一次流截断 / 上游流故障累积的劣化分权重。应低于空轮次：这类错误更偏向上游。
    #[serde(default = "default_credential_degrade_stream_weight")]
    pub credential_degrade_stream_weight: f64,

    /// 自愈最小间隔秒数（默认 300，0 表示不限）。
    ///
    /// 所有可调度账号都失效时，调度器会自动重新启用因连续失败被禁用的账号。同一个账号两次自愈
    /// 之间至少隔这么久，避免坏账号在"禁用→自愈→再禁用"之间来回打转、每轮都消耗请求。
    #[serde(default = "default_credential_auto_heal_min_interval_secs")]
    pub credential_auto_heal_min_interval_secs: u64,

    /// 同一个账号最多连续自愈几轮（默认 5，0 表示不限）。
    ///
    /// 自愈后还没有成功过一次就又被禁用，算连续一轮；有一次调用成功或管理员手动启用/重置后清零。
    /// 达到上限后不再自动恢复，等管理员处理。
    #[serde(default = "default_credential_auto_heal_max_consecutive_rounds")]
    pub credential_auto_heal_max_consecutive_rounds: u32,

    /// 可重试协议异常或无法分类错误的基础冷却秒数。
    #[serde(default = "default_credential_protocol_error_cooldown_secs")]
    pub credential_protocol_error_cooldown_secs: u64,

    /// 认证失败进入刷新/判定期间的基础冷却秒数。
    #[serde(default = "default_credential_auth_error_cooldown_secs")]
    pub credential_auth_error_cooldown_secs: u64,

    /// 同一凭据连续瞬态失败时的冷却退避倍率。
    #[serde(default = "default_credential_cooldown_backoff_multiplier")]
    pub credential_cooldown_backoff_multiplier: f64,

    /// 冷却退避随机抖动百分比，范围 0..=100。
    #[serde(default = "default_credential_cooldown_jitter_percent")]
    pub credential_cooldown_jitter_percent: u32,

    /// 冷却结束后的降权观察窗口秒数。
    #[serde(default = "default_credential_probation_secs")]
    pub credential_probation_secs: u64,

    /// 单个凭据临时冷却最长秒数，用于限制 Retry-After 头的影响范围。
    #[serde(default = "default_credential_max_cooldown_secs")]
    pub credential_max_cooldown_secs: u64,

    /// 单个请求等待凭据可调度的最长秒数。
    ///
    /// `0` 表示不限制等待时间；`>0` 时，如果所有可用凭据持续处于冷却、
    /// 本地限流或并发占满状态，超过该时间后返回明确的本地调度限流错误。
    #[serde(default = "default_credential_dispatch_max_wait_secs")]
    pub credential_dispatch_max_wait_secs: u64,

    /// 同一会话在单个凭据上的最大并发请求数。
    ///
    /// `0` 表示等于该凭据自身的并发上限（同一会话的并发全部叠在绑定账号上，对上游缓存最友好）；
    /// `>0` 时，同一会话在绑定账号上的并发达到该值后，后续并发请求临时借用其他账号，不改绑。
    #[serde(default)]
    pub credential_session_max_concurrent_requests: u32,

    /// Kiro 上游响应头最长等待秒数。
    ///
    /// 只限制请求发出到拿到响应头的阶段；响应头之后的流式 body 读取仍由
    /// Anthropic SSE 层的上游 idle timeout 控制，避免长输出被整段请求超时误杀。
    /// `0` 表示关闭该额外保护，仅使用底层 HTTP client 的全局超时。
    #[serde(default = "default_kiro_upstream_response_timeout_secs")]
    pub kiro_upstream_response_timeout_secs: u64,

    /// Kiro 上游流式响应正文的静默超时秒数。
    ///
    /// 响应头回来后，如果 eventstream 在该时间内没有任何新 chunk，就按上游
    /// stream idle 处理并释放并发占用。`0` 表示使用默认值，避免错误关闭保护。
    #[serde(default = "default_kiro_upstream_stream_idle_timeout_secs")]
    pub kiro_upstream_stream_idle_timeout_secs: u64,

    /// 单次上游响应正文的总时长上限秒数（默认 3600，0 关闭，最大 86400）。
    ///
    /// 静默超时只管"多久没有新数据"；上游以低于静默超时的间隔持续滴流时，一个请求会一直
    /// 占着账号并发。超过该时长后结束本次响应并释放并发，流式以错误事件结束。
    #[serde(default = "default_kiro_upstream_stream_max_duration_secs")]
    pub kiro_upstream_stream_max_duration_secs: u64,

    /// 下游流式响应的保活心跳间隔秒数（1–300）。
    ///
    /// 上游暂时没有新内容时，按该间隔向客户端发送保活事件，防止客户端或中间代理
    /// 因空闲断开。
    #[serde(default = "default_stream_keepalive_interval_secs")]
    pub stream_keepalive_interval_secs: u64,

    /// 首个上游内容到达前，最多静默保留多少秒（0–60，默认 15）。
    ///
    /// 窗口内不向客户端写任何字节，以便上游失败时无感换号重试；超过窗口仍无输出时，
    /// 先发出 message_start 并开始保活，此后不再做首输出前换号。0 表示一直保留到首个输出。
    #[serde(default = "default_stream_pre_output_hold_secs")]
    pub stream_pre_output_hold_secs: u64,

    /// 上游响应头之后等待首个内容事件的上限秒数（0 关闭，默认 0，最大 3600）。
    ///
    /// 超时后主动断开上游并释放账号并发：尚未向客户端写入时按首输出前重试换号，
    /// 已写入时以 overloaded_error 结束流。已有输出之后的静默仍由上游流静默超时控制。
    #[serde(default = "default_stream_first_output_timeout_secs")]
    pub stream_first_output_timeout_secs: u64,

    /// 是否允许流式响应在尚未向下游发送任何 SSE 字节前，对上游流读取/空闲/错误事件进行重试。
    ///
    /// 该开关只覆盖“下游尚未提交”的安全窗口。只要已经发送过 message_start、ping、
    /// text/thinking/tool_use 或 error 等任意 SSE 字节，就不会自动换号重试，避免重复工具调用
    /// 或事件乱序。
    #[serde(default = "default_kiro_upstream_stream_retry_enabled")]
    pub kiro_upstream_stream_retry_enabled: bool,

    /// 单个请求在“未向下游提交”窗口内，普通首输出前错误最多尝试多少次上游
    /// （包含首次调用；默认 6）。
    ///
    /// 流式和非流式共用，覆盖流读取错误、流静默/首输出超时、2xx 错误事件和 EventStream
    /// 不完整。只有 usage/metadata 的空轮次使用独立的
    /// `kiroUpstreamUsageOnlyRetryMaxAttempts`。实际发送次数同时受
    /// `inferenceUpstreamMaxAttempts` 约束。0/1 都等价于不额外重试。
    #[serde(default = "default_kiro_upstream_stream_retry_max_attempts")]
    pub kiro_upstream_stream_retry_max_attempts: u32,

    /// 只有 usage/metadata、没有 assistant/reasoning/tool 输出的空轮次最多尝试多少次上游
    /// （包含首次调用；默认 2）。流式和非流式共用，1 表示关闭空轮重试；实际发送次数仍受
    /// `inferenceUpstreamMaxAttempts` 约束。
    #[serde(default = "default_kiro_upstream_usage_only_retry_max_attempts")]
    pub kiro_upstream_usage_only_retry_max_attempts: u32,

    /// 单个下游 Messages 请求允许发出的推理上游 HTTP 请求硬上限。
    ///
    /// 本地凭据重试、首输出前流重试、payload/cachePoint 重试、外部池 failover
    /// 和本地 rescue 共享这一预算。该值与账号、外部池数量无关。
    #[serde(default = "default_inference_upstream_max_attempts")]
    pub inference_upstream_max_attempts: u32,

    /// Entire request's first semantic-output deadline, including credential
    /// waits, response headers, retries and local/external handoffs. Zero
    /// preserves the existing unlimited request clock. Per-attempt stream
    /// limits remain independent and may expire earlier.
    #[serde(default)]
    pub inference_first_output_timeout_secs: u64,

    /// 单个下游请求允许发出的辅助上游 HTTP 请求硬上限。
    ///
    /// Token refresh 与 enterprise profile discovery 共享该 request-scoped 预算；
    /// 不计入 inferenceUpstreamMaxAttempts，也不受提示词注入开关控制。
    #[serde(default = "default_auxiliary_upstream_max_attempts")]
    pub auxiliary_upstream_max_attempts: u32,

    /// 单实例同时执行的辅助上游 HTTP 请求硬上限。
    ///
    /// 达到上限时 fail-fast，不进入无界等待队列。该边界独立于普通请求 admission。
    #[serde(default = "default_auxiliary_upstream_max_concurrent_requests")]
    pub auxiliary_upstream_max_concurrent_requests: u32,

    /// Token refresh 辅助通道的 RPM 硬上限。
    ///
    /// 配置 Redis 时这是跨实例共享上限；未配置 Redis 时是单进程上限。
    #[serde(default = "default_token_refresh_max_rpm")]
    pub token_refresh_max_rpm: u32,

    /// Token refresh 通道允许立即消耗的 token bucket 容量。
    #[serde(default = "default_token_refresh_burst")]
    pub token_refresh_burst: u32,

    /// 是否启用闲置账号的后台 Token 主动刷新。
    #[serde(default = "default_token_refresh_background_enabled")]
    pub token_refresh_background_enabled: bool,

    /// 后台 Token 扫描间隔（秒）。
    #[serde(default = "default_token_refresh_background_interval_secs")]
    pub token_refresh_background_interval_secs: u64,

    /// 后台 Token 主动刷新提前量（秒）。
    #[serde(default = "default_token_refresh_background_lead_secs")]
    pub token_refresh_background_lead_secs: u64,

    /// 后台 Token 刷新错峰抖动（实验项，默认关闭）。
    ///
    /// 打开后，后台主动刷新不再按统一的 `tokenRefreshBackgroundLeadSecs` 判定到期，
    /// 而是给每个凭据叠加一个由凭据 id 确定性派生的提前量收缩（0..=jitterMaxSecs），
    /// 把 "整池同时刷新" 的集群特征打散到提前量窗口内。带宽被钳制到
    /// `tokenRefreshBackgroundLeadSecs - 60`，刷新仍保证发生在过期前至少 60 秒。
    #[serde(default)]
    pub token_refresh_background_jitter_enabled: bool,

    /// 每凭据刷新提前量收缩的最大秒数。默认 900；实际生效带宽取
    /// `min(jitterMaxSecs, tokenRefreshBackgroundLeadSecs - 60)`。
    #[serde(default = "default_token_refresh_background_jitter_max_secs")]
    pub token_refresh_background_jitter_max_secs: u64,

    /// 库存账号两次续期的最短间隔（秒）。库存账号不调用模型，续期只为保住 refreshToken，
    /// 不必跟着 access token 每小时轮换；续期与账号池共用后台开关和 Token 刷新限流。
    #[serde(default = "default_inventory_renew_min_interval_secs")]
    pub inventory_renew_min_interval_secs: u64,

    /// 每轮后台扫描最多续期的库存账号数，避免库存占满共享的 Token 刷新额度。
    #[serde(default = "default_inventory_renew_max_per_pass")]
    pub inventory_renew_max_per_pass: u32,

    /// 上游 eventstream idle timeout 发生在下游提交前时是否允许重试。
    #[serde(default = "default_true")]
    pub kiro_upstream_stream_retry_on_idle_timeout: bool,

    /// 上游 body read error 发生在下游提交前时是否允许重试。
    #[serde(default = "default_true")]
    pub kiro_upstream_stream_retry_on_read_error: bool,

    /// 上游 2xx JSON 错误体、流内 error/invalidState 等状态错误发生在下游提交前时是否允许重试。
    #[serde(default = "default_true")]
    pub kiro_upstream_stream_retry_on_status_error: bool,

    /// Kiro 上游基础 URL 覆盖。
    ///
    /// 默认 `None` 时使用官方 `https://q.{region}.amazonaws.com`。仅用于本地压测、
    /// staging 或显式内网代理验证；生产不配置时不会改变官方调用协议。
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kiro_upstream_base_url: Option<String>,

    /// 单次上游调用最多尝试多少个凭据/重试轮次。
    ///
    /// `0` 表示自动使用 3 次固定预算，不随凭据池规模增长；
    /// `>0` 表示显式上限，用于限制单次请求在大凭据池下的最长故障转移时间。
    #[serde(default)]
    pub credential_retry_max_attempts: u32,

    /// 是否允许部分提示/协议逻辑 400 错误换未尝试账号重试。
    ///
    /// 默认关闭，保持 400 请求错误直接失败的原语义。
    #[serde(default)]
    pub credential_prompt_logic_retry_enabled: bool,

    /// 提示/协议逻辑 400 错误最多换号重试次数。
    ///
    /// 仅在 `credentialPromptLogicRetryEnabled=true` 时生效；0 表示开启时默认 1 次。
    #[serde(default)]
    pub credential_prompt_logic_retry_max_attempts: u32,

    /// 上游 region（端点）轮换总开关。
    ///
    /// 默认关闭，关闭时一律使用改造之前的端点（凭据自身解析出的 region），
    /// 便于某个端点不可用导致调度持续失败时一键回退。
    ///
    /// 开启后在官方支持的 `us-east-1` / `eu-central-1` 两个端点之间轮换
    /// （见 `KIRO_ROTATION_REGIONS`，对齐 kiro-rs-main）。具体端点由程序内置，
    /// 无需用户配置——Kiro/Q 上游只在这两个端点提供服务，填其他值只会打到
    /// 不存在的域名上。顺序按凭据自身 region 决定：`eu-*` 账号优先 `eu-central-1`。
    ///
    /// 该开关与狂暴模式完全独立、互不影响：普通模式下也可以单独开启端点轮换重试。
    #[serde(default)]
    pub kiro_upstream_region_rotation_enabled: bool,

    /// 是否允许把带有 Profile ARN 的账号请求发送到与 ARN 区域不同的备用 Region。
    ///
    /// 默认关闭。开启 Region rotation 后，仍需显式打开此开关才会尝试异 Region
    /// Profile；关闭时只允许与 Profile ARN 区域一致的候选。
    #[serde(default)]
    pub kiro_region_profile_arn_mismatch_allowed: bool,

    /// 本地账号 429 狂暴轮换模式主开关。
    ///
    /// 默认关闭。关闭时所有调度、重试与冷却行为与引入该特性之前逐项一致。
    /// 开启后遇到可重试的 429/瞬态失败会优先换账号重试，把所有账号轮一遍后
    /// 再切换到下一个 region，构成 `账号 × region` 的笛卡尔积遍历。
    ///
    /// 仅作用于本地账号；外部池有独立的重试管线，不受该开关影响。
    #[serde(default)]
    pub local_berserk_mode_enabled: bool,

    /// 狂暴模式下 `账号 × region` 最多完整轮换几轮。
    ///
    /// 仅在 `localBerserkModeEnabled=true` 时生效；合法范围 1..=10，
    /// 0 等价于 1 轮。总尝试上限为 `账号数 × region数 × 轮数`。
    #[serde(default = "default_local_berserk_max_rounds")]
    pub local_berserk_max_rounds: u32,

    /// 狂暴模式跨轮次退避毫秒数。
    ///
    /// 同一轮内切换账号不等待（不同账号不共享上游限流配额）；
    /// 一轮全部失败后等待该时长再开始下一轮，避免连环撞墙放大限流。
    #[serde(default = "default_local_berserk_round_delay_ms")]
    pub local_berserk_round_delay_ms: u64,

    /// 账号防封总开关。
    ///
    /// 默认开启。关闭后本区块里的行为开关（会话粘住账号、请求节拍抖动）全部
    /// 停用，调度退回"每次请求独立选号、无延迟发送"的原始行为；设备指纹、
    /// 代理、Region 轮换、429 冷却等基础能力不受它影响，仍按各自配置生效。
    #[serde(default = "default_true")]
    pub account_protection_enabled: bool,

    /// 会话粘住账号：同一会话固定由同一账号处理。
    ///
    /// 默认开启。避免"同一个对话在多个账号之间漂移"的关联特征。
    /// 需 `accountProtectionEnabled` 同时为 true 才生效。
    #[serde(default = "default_true")]
    pub account_protection_session_sticky_enabled: bool,

    /// 上游请求节拍抖动。
    ///
    /// 默认关闭。开启后每次上游对话发送（含换账号重试的首个路由）在真正发出
    /// 前随机等待 `requestJitterMinMs..requestJitterMaxMs` 毫秒，打散固定请求
    /// 节拍。需 `accountProtectionEnabled` 同时为 true 才生效。
    #[serde(default)]
    pub account_protection_request_jitter_enabled: bool,

    /// 请求节拍抖动的最小等待毫秒数。默认 30。
    #[serde(default = "default_account_protection_jitter_min_ms")]
    pub account_protection_request_jitter_min_ms: u64,

    /// 请求节拍抖动的最大等待毫秒数。默认 400。
    #[serde(default = "default_account_protection_jitter_max_ms")]
    pub account_protection_request_jitter_max_ms: u64,

    /// 丢弃会话消息里注入的系统提示块。
    ///
    /// 默认关闭。开启后，消息文本里以 `<system-reminder>` 开头的整块内容
    /// （Claude Code 注入的项目/用户指令，如 AGENTS.md 全文）会在进入转换
    /// 前被整块移除；某个消息因此变空时该消息一并移除。客户端自身的
    /// `system` 数组不受影响，身份提示保持完整。
    #[serde(default)]
    pub strip_system_reminders_enabled: bool,

    /// 并发占用 lease 的最大存活秒数。
    ///
    /// `0` 表示不自动回收；`>0` 时，调度前会清理超过该时间仍未释放的占用，
    /// 避免异常路径导致某个凭据永久被视为并发占满。
    #[serde(default = "default_credential_in_flight_lease_max_secs")]
    pub credential_in_flight_lease_max_secs: u64,

    /// 全局最大并发调度请求数。默认给新初始化配置一个硬上限；`0` 表示不限制。
    #[serde(default = "default_dispatch_global_max_concurrent_requests")]
    pub dispatch_global_max_concurrent_requests: u32,

    /// 全局最多允许等待调度容量的请求数。默认限制等待放大；`0` 表示不限制。
    #[serde(default = "default_dispatch_max_queued_requests")]
    pub dispatch_max_queued_requests: u32,

    /// 本地凭据调度容量是否按请求 token 量级加权。
    ///
    /// 默认关闭；关闭时不会在调度前做额外 token 估算，也不会改变并发/RPM 口径。
    /// 开启后只影响本地凭据池，外部池仍按外部池自己的并发配置调度。
    #[serde(default)]
    pub weighted_capacity: WeightedCapacityConfig,

    /// 新凭据预热请求次数，每次真实请求成功减 1，不会伪造 success_count。
    /// 预热期内，只要有就绪凭据可调度，预热凭据就按配额限流（见 `credential_warmup_selection_percent`）。
    #[serde(default = "default_credential_warmup_requests")]
    pub credential_warmup_requests: u32,

    /// 预热起始比例：预热凭据起步时的流量为同档位就绪凭据平均流量的这个百分比，
    /// 随预热进度线性升到 100%。只在有就绪凭据可调度时限流；没有时预热凭据照常接溢出流量。
    /// `0` 表示有就绪凭据时预热凭据只接溢出流量。所有负载均衡模式都生效。
    #[serde(default = "default_credential_warmup_selection_percent")]
    pub credential_warmup_selection_percent: u32,

    /// 已有就绪凭据可用时，所有预热凭据合计最多承接的近期流量百分比。
    /// 就绪凭据很少时会自动放宽，保证就绪凭据不超过公平份额的 2 倍。
    #[serde(default = "default_credential_warmup_max_selection_percent")]
    pub credential_warmup_max_selection_percent: u32,

    /// 输入压缩配置。默认不启用；启用后默认只做 whitespace 压缩。
    #[serde(default)]
    pub compression: CompressionConfig,

    /// 多模态图片/文件预处理配置。
    ///
    /// safe 保持现有行为：展开本地 file_id、下载安全远程 URL、识别并修正 base64 图片媒体类型。
    /// light 不下载、不展开、不 decode 校正图片，只让 inline base64/data URL 进入协议转换。
    #[serde(default)]
    pub image_processing: ImageProcessingConfig,

    /// 本地 Anthropic -> Kiro 协议转换能力配置。
    #[serde(default)]
    pub body_conversion: BodyConversionConfig,

    /// 代理写进上游请求的提示词：每一项的全局默认、可编辑文本和按路由的显式设置。
    #[serde(default)]
    pub prompt_injection: PromptInjectionConfig,

    /// 按路由控制的功能（`-thinking` 模型名、thinking 触发、渠道信息过滤、WebSearch 模型驱动）。
    #[serde(default)]
    pub route_features: RouteFeaturesConfig,

    /// `/v1/models` 只列出 Claude 模型，避免非 Claude 上游目录暴露渠道。
    #[serde(default)]
    pub claude_models_only: bool,

    /// 归因纯净档：一次关掉所有会改写 system、历史结构或 usage 的代理行为。
    ///
    /// 用于 CCTest 之类的模型归因自证。只影响"代理自己加的东西"，不动协议必需的转换：
    /// system 折叠、`msg_` 信封、签名合成仍然生效。默认关闭，日常使用不受影响。
    #[serde(default)]
    pub attribution_clean: bool,

    /// 按订阅等级统一设置的允许模型（key 为 `free`、`pro`、`power` 等订阅等级）。账号自己
    /// 设置了支持模型时以账号为准；没设置时按所属等级的列表限制；等级没有列表时不限制。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subscription_model_lists: SubscriptionModelLists,

    /// 旧配置字段，只用于迁移，加载后转换成上面三个字段。
    #[serde(default, skip_serializing)]
    pub prompt_steering: Option<serde_json::Value>,

    /// Messages 请求缺少顶层 max_tokens 时的入口兼容策略。
    #[serde(default)]
    pub missing_max_tokens: MissingMaxTokensConfig,

    /// 请求参数兼容开关，见 [`LocalRequestCompatConfig`]。
    #[serde(default)]
    pub local_request_compat: LocalRequestCompatConfig,

    /// Kiro payload shaping 配置。默认只压缩旧历史和明显冗余，不截断当前输入。
    #[serde(default)]
    pub payload_shaping: PayloadShapingConfig,

    /// 发送 Kiro 上游前启用最终 payload 防护。
    ///
    /// 防护在 Anthropic -> Kiro 转换之后运行，按 Kiro weighted 口径裁剪旧历史，
    /// 并修复 Kiro 容易返回 `400 Improperly formed request` 的工具配对边界。
    #[serde(default = "default_payload_guard_enabled")]
    pub payload_guard_enabled: bool,

    /// payload guard 大小裁剪触发模式。
    #[serde(default = "default_payload_guard_mode")]
    pub payload_guard_mode: PayloadGuardMode,

    /// 上游输入过长后的处理方式，见 [`PayloadTooLongHandling`]。
    #[serde(default)]
    pub payload_too_long_handling: PayloadTooLongHandling,

    /// 通用 payload 的本地 byte soft target 和按大小处理总开关。Kiro local path
    /// 的真实体积判断由 `payload_guard_kiro_max_weight` 提供；`0` 表示不按大小
    /// 整形或裁剪，但仍执行协议修复。该字段不是入站 hard limit；无法安全裁剪时
    /// 会记录 `still_oversized` 并由上游裁决。
    #[serde(default = "default_payload_guard_max_bytes")]
    pub payload_guard_max_bytes: usize,

    /// Kiro 上游真实 payload 体积的字符集加权裁剪目标。
    ///
    /// 与 `payloadGuardMaxBytes` 不同，本字段只用于 Kiro local path：
    /// ASCII 字符计 1，非 ASCII 字符计 8。`payloadGuardMaxBytes=0`
    /// 仍表示关闭所有按大小触发的整形/裁剪。
    #[serde(default = "default_payload_guard_kiro_max_weight")]
    pub payload_guard_kiro_max_weight: usize,

    /// 外部/Anthropic byte guard 的安全余量字节数。
    ///
    /// 当 `payloadGuardMaxBytes > 0` 时，外部/Anthropic byte path 的实际裁剪目标为
    /// `payloadGuardMaxBytes - payloadGuardSafetyMarginBytes`。Kiro local path 使用
    /// `payloadGuardKiroMaxWeight`，不把这个 byte margin 当成 weighted 阈值。
    #[serde(default = "default_payload_guard_safety_margin_bytes")]
    pub payload_guard_safety_margin_bytes: usize,

    /// payload 超限时是否允许裁剪最旧历史。关闭后只执行轻量协议修复；
    /// 仍超预算的请求会标记 `still_oversized` 并继续透传给 Kiro。
    #[serde(default = "default_payload_guard_trim_history")]
    pub payload_guard_trim_history: bool,

    /// 外部备用池请求是否复用同一套 payload guard / shaping 配置。
    ///
    /// 开启后，外部池转发 Anthropic 请求前也会按 `payloadGuardMode`、
    /// `payloadGuardMaxBytes` 和 `payloadShaping` 处理超长上下文；不会为外部池复制
    /// 第二套阈值或裁剪规则。关闭后外部池保持原始请求体透传。
    #[serde(default = "default_payload_guard_external_enabled")]
    pub payload_guard_external_enabled: bool,

    /// 是否把 Anthropic tool cache_control 转成 Kiro cachePoint 发送给上游。
    ///
    /// 默认关闭；开启后仅对实际发送给 Kiro 的工具定义插入 cachePoint。
    #[serde(default = "default_kiro_cache_point_enabled")]
    pub kiro_cache_point_enabled: bool,

    /// cachePoint 第一阶段只根据工具上的 cache_control 插入，不自动改写系统消息或历史消息。
    #[serde(default = "default_kiro_cache_point_tools_only")]
    pub kiro_cache_point_tools_only: bool,

    /// 是否把 cachePoint 插入计划写入 payload diagnostics，便于定位上游 body invalid。
    #[serde(default = "default_kiro_cache_point_record_plan")]
    pub kiro_cache_point_record_plan: bool,

    /// 负载均衡模式（"priority" 或 "balanced"）。balanced 先按账号优先级分层，
    /// 再在同优先级账号内按负载与近期选中次数均衡。
    #[serde(default = "default_load_balancing_mode")]
    pub load_balancing_mode: String,

    /// 健康调度的错误率 EWMA 新样本权重。
    #[serde(default = "default_scheduler_error_ewma_alpha")]
    pub scheduler_error_ewma_alpha: f64,

    /// 健康调度的配置优先级权重。
    #[serde(default = "default_scheduler_priority_weight")]
    pub scheduler_priority_weight: f64,

    /// 健康调度的实时并发负载权重。
    #[serde(default = "default_scheduler_load_weight")]
    pub scheduler_load_weight: f64,

    /// 健康调度的近期错误率权重。
    #[serde(default = "default_scheduler_error_weight")]
    pub scheduler_error_weight: f64,

    /// 健康调度的延迟 EWMA 权重。
    #[serde(default = "default_scheduler_latency_weight")]
    pub scheduler_latency_weight: f64,

    /// 健康调度的恢复观察期惩罚权重。
    #[serde(default = "default_scheduler_probation_weight")]
    pub scheduler_probation_weight: f64,

    /// 健康调度的近期选中压力权重，用于降低短窗口内被过度选中的凭据。
    #[serde(default = "default_scheduler_selection_pressure_weight")]
    pub scheduler_selection_pressure_weight: f64,

    /// 健康调度的总选中次数权重。默认关闭，仅建议作为极弱长期均衡信号。
    #[serde(default = "default_scheduler_total_selection_weight")]
    pub scheduler_total_selection_weight: f64,

    /// 健康模式在得分最佳的前 N 个候选中加权抽样，降低并发抢占集中度。
    #[serde(default = "default_scheduler_top_k")]
    pub scheduler_top_k: u32,

    /// 调度失败诊断中最多记录多少个账号样本。
    ///
    /// 只影响内部 usage/trace 元数据，不影响对下游返回的统一错误。
    #[serde(default = "default_selection_failure_sample_limit")]
    pub selection_failure_sample_limit: usize,

    /// 是否记录调度失败的账号样本明细。
    ///
    /// 关闭后仍会保留原因计数和主原因，但不写入具体账号样本。
    #[serde(default = "default_selection_failure_record_enabled")]
    pub selection_failure_record_enabled: bool,

    /// Anthropic 兼容 profile（默认 claude-code）。
    #[serde(default = "default_compat_profile")]
    pub compat_profile: CompatProfile,

    /// Kiro IDE agent-mode header 策略（默认 vibe，保持现有成功链路）。
    #[serde(default = "default_kiro_agent_mode_strategy")]
    pub kiro_agent_mode_strategy: KiroAgentModeStrategy,

    /// 请求模型解析策略（默认 compatible）。
    ///
    /// 控制 `sonnet`、`opus`、`default` 等短模型名，以及同 family 自动归一化
    /// 是否允许在发送上游前映射为当前 Kiro 可用模型。
    #[serde(default = "default_model_resolution_mode")]
    pub model_resolution_mode: ModelResolutionMode,

    /// 模型映射和兜底规则配置。
    #[serde(default)]
    pub model_mapping: ModelMappingConfig,

    /// 强制模型收敛：把 Claude 模型请求统一改发到配置的目标模型，对外保持请求模型。默认关闭。
    #[serde(default)]
    pub forced_model_mapping: super::forced_model_mapping::ForcedModelMappingConfig,

    /// 是否开启非流式响应的 thinking 块提取（默认 true）
    ///
    /// 启用后，非流式响应中的 `<thinking>...</thinking>` 标签会被解析为
    /// 独立的 `{"type": "thinking", ...}` 内容块,与流式响应行为一致。
    #[serde(default = "default_extract_thinking")]
    pub extract_thinking: bool,

    /// 强制隐藏响应中的思考文本；客户端 display 参数不能覆盖，默认关闭。
    #[serde(default)]
    pub force_hide_thinking: bool,

    #[serde(default)]
    pub reasoning_extraction_guard: ReasoningExtractionGuard,

    #[serde(default)]
    pub request_screening: RequestScreeningConfig,
    #[serde(default)]
    pub thinking_policy: super::thinking_policy::ThinkingPolicyConfig,

    /// 旧配置字段，只用于迁移：现在是 `routeFeatures` 的 `thinkingTrigger`。
    #[serde(default, skip_serializing)]
    pub thinking_trigger_mode: Option<ThinkingTriggerMode>,

    /// 本地 prompt-cache 模拟的目标 cache read 中心比例。
    ///
    /// 对 high-cache 生效；读取仍必须命中同一凭据、
    /// 会话、模型下已创建过的缓存前缀，不会凭空制造 cache read。实际比例会
    /// 围绕该值做小范围确定性浮动，避免每次都精确落在同一个百分比。
    #[serde(default = "default_prompt_cache_target_read_ratio")]
    pub prompt_cache_target_read_ratio: f64,

    /// high-cache 模拟专用的 total input 放大倍数。
    ///
    /// 只影响本地 high-cache usage 模拟，不影响真实 Kiro metadata cache。
    #[serde(default = "default_prompt_cache_token_scale")]
    pub prompt_cache_token_scale: f64,

    /// high-cache 模拟 total input 的上限。
    ///
    /// 触顶时会按稳定 fingerprint 做确定性 soft-cap 抖动，避免每次固定卡在上限。
    #[serde(default = "default_prompt_cache_max_simulated_input_tokens")]
    pub prompt_cache_max_simulated_input_tokens: i32,

    /// high-cache 模拟触顶 soft-cap 的最小扣减 token。
    #[serde(default = "default_prompt_cache_cap_jitter_min_tokens")]
    pub prompt_cache_cap_jitter_min_tokens: i32,

    /// high-cache 模拟触顶 soft-cap 的最大扣减 token。
    #[serde(default = "default_prompt_cache_cap_jitter_max_tokens")]
    pub prompt_cache_cap_jitter_max_tokens: i32,

    /// 基础输入达到该门槛后才启用 high-cache token scale，避免短测试请求被放大。
    #[serde(default = "default_prompt_cache_scale_min_input_tokens")]
    pub prompt_cache_scale_min_input_tokens: i32,

    /// 本地 prompt-cache creation 上报频次控制。
    #[serde(default)]
    pub prompt_cache_creation_control: PromptCacheCreationControlConfig,

    /// 本地 prompt-cache 每个会话 scope（conversation_id + 路由命名空间）最多保留的 fingerprint
    /// 条目。scope 不含账号，同一会话换号后仍命中同一组条目；键名里的 PerAccount 只为兼容保留。
    #[serde(default = "default_prompt_cache_max_entries_per_account")]
    pub prompt_cache_max_entries_per_account: usize,

    /// 本地 prompt-cache 全局最多保留的 fingerprint 条目。
    #[serde(default = "default_prompt_cache_max_entries_global")]
    pub prompt_cache_max_entries_global: usize,

    /// 本地 prompt-cache 单条 fingerprint 的最大 TTL 秒数。
    ///
    /// 实际 TTL 会取上游 cache_control TTL 与该值的较小值；默认值不会缩短现有 5m/1h 行为。
    #[serde(default = "default_prompt_cache_entry_ttl_secs")]
    pub prompt_cache_entry_ttl_secs: u64,

    /// 本地 prompt-cache 估算内存上限。
    #[serde(default = "default_prompt_cache_estimated_bytes_limit")]
    pub prompt_cache_estimated_bytes_limit: u64,

    /// 下游 usage 上报整理配置。
    ///
    /// 默认策略先应用，再按路径前缀使用最长匹配覆盖；只影响 response usage
    /// 和后台 usage record，不影响 prompt-cache reader 计算、tracker 更新和上游请求。
    #[serde(default)]
    pub reported_usage: ReportedUsageConfig,

    /// 路径级缓存策略覆盖。
    ///
    /// 旧的全局 prompt-cache/cachePoint/reportedUsage 字段仍作为默认值；这里可以按路径前缀
    /// 覆盖高缓存模拟、写入频次控制、usage 上报和真实 cachePoint 行为。
    #[serde(default)]
    pub cache_policy: CachePolicyConfig,

    /// 自定义 high-cache 路由前缀。
    ///
    /// 只允许 `/dfcache/{name}` 形式，实际模型接口为
    /// `/dfcache/{name}/v1/messages` 等。未列入这里的 `/dfcache/*`
    /// 路径会直接报错，避免误放开未知路由。
    #[serde(default)]
    pub defined_cache_routes: Vec<String>,

    /// Route scenario most recently applied in full from the admin route scenario page; only
    /// used to show which scenario is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_route_scenario_id: Option<u64>,

    /// 请求级 usage record 内存保留上限。
    #[serde(default = "default_usage_record_limit")]
    pub usage_record_limit: usize,

    /// tool-use 格式错误的内部 JSONL 诊断记录。详细内容不写入 usage 数据库。
    #[serde(default)]
    pub tool_format_debug: ToolFormatDebugConfig,

    /// 定向请求抓取：空回失败的请求体、tool_choice 请求的回复，用于本地回放。默认关闭。
    #[serde(default)]
    pub request_capture: RequestCaptureConfig,

    /// Admin 高缓存请求阈值。
    #[serde(default = "default_high_cache_threshold")]
    pub high_cache_threshold: i32,

    /// 默认端点名称（凭据未显式指定 endpoint 时使用，默认 "cli"）。
    ///
    /// 端点族 `cli` / `ide` 会按 [`Self::cli_protocol_version`] /
    /// [`Self::ide_protocol_version`] 解析到具体协议版本（legacy 或 responses）。
    #[serde(default = "default_endpoint")]
    pub default_endpoint: String,

    /// CLI 协议版本：`legacy`（generateAssistantResponse）或 `responses`（/v1/responses，默认）。
    ///
    /// 仅当凭据未显式指定 endpoint 且全局端点为 `cli` 族时生效。
    #[serde(default = "default_cli_protocol_version")]
    pub cli_protocol_version: String,

    /// IDE 协议版本：`legacy`（generateAssistantResponse，默认）或 `responses`（/v1/responses）。
    ///
    /// 仅当凭据未显式指定 endpoint 且全局端点为 `ide` 族时生效。
    #[serde(default = "default_ide_protocol_version")]
    pub ide_protocol_version: String,

    /// 是否允许一次请求在同认证类型的协议端点之间故障转移。
    ///
    /// 默认关闭；关闭时只使用凭据 endpoint 或 defaultEndpoint，保持现有行为。
    #[serde(default)]
    pub kiro_endpoint_fallback_enabled: bool,

    /// 协议端点候选顺序。候选必须已注册且声明支持当前凭据认证类型。
    ///
    /// 该字段只描述运行时顺序，不改变凭据的 primary endpoint，也不参与认证 Region
    /// 或 API Region 的解析。空列表等价于没有备用端点。
    #[serde(default = "default_kiro_endpoint_fallback_order")]
    pub kiro_endpoint_fallback_order: Vec<String>,

    /// 是否对 `cli`（旧 generateAssistantResponse wire）端点启用官方 CLI 3.14 的
    /// `GetFeatureConfiguration` 旗标探测与 429 降级。
    ///
    /// 默认关闭，行为与引入该能力之前完全一致。开启后，`cli` 端点凭据在首个推理请求前
    /// 会向 runtime 根路径 POST 一次 `KiroRuntimeService.GetFeatureConfiguration`（按凭据
    /// 缓存，读失败保持 legacy 且不阻断请求）；上游命中 `create_response` 旗标时推理改走
    /// `cli-responses`，旧 wire 收到 `USER_REQUEST_RATE_EXCEEDED` 429 时触发旗标复查并在
    /// 同一账号内降级重发，不改变账号调度语义。
    #[serde(default)]
    pub kiro_cli_feature_config_probing_enabled: bool,

    /// 同账号端点轮换开关（实验性，默认关闭）。
    ///
    /// 关闭时每凭据仍钉死单一端点（凭据显式 endpoint 或全局默认端点解析链），
    /// 行为与引入该开关之前完全一致。开启后，仅当凭据未显式指定 `endpoint`、
    /// 认证类型可判定、凭据级客户端画像（`kiroVersion`/`systemVersion`/
    /// `nodeVersion`）三项全部显式配置时，按请求数在该凭据认证类型可用的已注册
    /// 推理端点间轮换。端点 × 认证矩阵硬绑定不受影响：API Key 凭据只在
    /// `cli`/`cli-responses` 间轮换，OAuth 凭据在除 `cli` 外的七个端点间轮换。
    /// 轮换首个请求仍使用现状解析端点，其后按固定候选序循环。
    #[serde(default)]
    pub same_account_endpoint_rotation_enabled: bool,

    /// 出站请求节奏平滑开关（实验性，默认关闭）。
    ///
    /// 与 `requestAdmission` 的入站排队语义无关：这里只对发往上游的推理请求在
    /// 物理发送前领取全局匀速槽位，把同时到达的突发在时间轴上摊开（微秒级间隔）。
    /// 关闭时不添加任何延迟，行为与引入该开关之前完全一致。
    #[serde(default)]
    pub upstream_request_pacing_enabled: bool,

    /// 节奏平滑的目标发送间隔（微秒）。开启 `upstreamRequestPacingEnabled` 后，
    /// 相邻两次上游推理发送至少间隔该时长；默认 1000（1ms）。
    #[serde(default = "default_upstream_request_pacing_interval_micros")]
    pub upstream_request_pacing_interval_micros: u64,

    /// 节奏平滑的单请求最大等待（微秒）。
    ///
    /// 需要等待超过该上限的请求直接放行（fail-open，不排队、不积压突发债务）；
    /// 默认 100000（100ms）。
    #[serde(default = "default_upstream_request_pacing_max_delay_micros")]
    pub upstream_request_pacing_max_delay_micros: u64,

    /// 是否在响应头中暴露代理改写动作（默认 false）。
    ///
    /// 启用后，凡涉及消息合并 / 孤立 tool_use|tool_result 清理 / thinking 覆写等
    /// 代理侧的隐式改写都会通过 `x-kiro-rs-warnings` 响应头汇总反馈，便于排查。
    /// 仅写头，不会修改响应体，对客户端无副作用。
    #[serde(default = "default_expose_proxy_warnings")]
    pub expose_proxy_warnings: bool,

    /// 是否自动清理过期审计日志（含账号异动）。默认关闭：升级后不删除任何已有记录，
    /// 由管理员在审计页确认后手动开启。
    #[serde(default)]
    pub audit_log_retention_enabled: bool,

    /// 审计日志保留天数；开启自动清理后，后台按批删除更早的记录。
    #[serde(default = "default_audit_log_retention_days")]
    pub audit_log_retention_days: u32,

    /// 是否开放免登录的只读号池页面（`/ui/pool`，接口 `/api/public/pool`）。默认关闭：
    /// 关闭时接口返回 404，升级后不会对外暴露任何账号信息。
    #[serde(default)]
    pub public_pool_view_enabled: bool,

    /// 只读号池页面怎么展示 Free 账号：显示为某个付费档位，或者不展示。只影响该页面。
    #[serde(default)]
    pub public_pool_free_accounts: PublicPoolFreeAccounts,

    /// 外部备用号池和直连/预检 fallback 策略。
    #[serde(default)]
    pub external_pools: ExternalPoolsConfig,

    /// 舰队级风控熔断（1h 滑窗防连坐，实验项，默认关闭）。
    ///
    /// 打开后按滑动窗口统计风控类事故（上游风控禁用、CYBER 拒答、429 临时风控转冷却），
    /// 同一凭据窗口内只计一次；事故数达到 `max(minIncidents, 账号数 / accountDivisor)` 时
    /// 触发熔断：暂停后续自动隔离（风控禁用）动作并转人工，窗口内事故老化后自动恢复。
    /// 与冷却体系、`localPoolCircuit` 完全解耦，不拦请求，只停自动隔离。
    #[serde(default)]
    pub fleet_risk_breaker: FleetRiskBreakerConfig,

    /// vm 二期：真 kiro-cli 进程槽位（默认关闭，纯新增）。
    #[serde(default)]
    pub slots: SlotsConfig,

    /// 与配置在同一行读取。新行尚未持久化时为 None，备份及文件不能指定数据库版本。
    #[serde(skip)]
    pub(crate) runtime_config_db_version: Option<i64>,

    /// 仅在筛查配置变化时轮换，已配置的密钥换新也能使旧草稿失效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) screening_change_id: Option<String>,

    /// 配置文件路径（运行时元数据，不写入 JSON）
    #[serde(skip)]
    config_path: Option<PathBuf>,
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    8080
}

fn default_region() -> String {
    "us-east-1".to_string()
}

fn default_kiro_endpoint_fallback_order() -> Vec<String> {
    vec![
        "codewhisperer".to_string(),
        "amazonq".to_string(),
        "runtime".to_string(),
    ]
}

fn default_upstream_request_pacing_interval_micros() -> u64 {
    crate::kiro::pacing::DEFAULT_UPSTREAM_REQUEST_PACING_INTERVAL_MICROS
}

fn default_upstream_request_pacing_max_delay_micros() -> u64 {
    crate::kiro::pacing::DEFAULT_UPSTREAM_REQUEST_PACING_MAX_DELAY_MICROS
}

const CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION: u32 = 16;

impl Config {
    /// 上游请求头里实际使用的 Kiro 客户端版本：显式 active override 优先，
    /// 否则使用配置的 `kiro_version`。自动检查发现的 candidate 不会自动应用。
    pub fn effective_kiro_version(&self) -> String {
        self.kiro_version_request_snapshot
            .clone()
            .unwrap_or_else(|| crate::kiro::kiro_version::effective_version(&self.kiro_version))
    }

    pub(crate) fn pin_kiro_version_for_request(&mut self, version: String) {
        self.kiro_version_request_snapshot = Some(version);
    }

    pub(crate) fn snapshot_kiro_version_for_request(&mut self) {
        let version = self.effective_kiro_version();
        self.pin_kiro_version_for_request(version);
    }

    pub(crate) fn legacy_auto_sync_migration_pending(&self) -> bool {
        self.kiro_version_legacy_auto_sync_migration
    }

    pub(crate) fn clear_legacy_auto_sync_migration_marker(&mut self) {
        self.kiro_version_legacy_auto_sync_migration = false;
    }

    /// 解析全局默认端点：端点族 `cli` / `ide` 按协议版本映射到具体端点。
    ///
    /// - `cli` + `responses`（默认）→ `cli-responses`
    /// - `cli` + `legacy` → `cli`
    /// - `ide` + `responses` → `ide-responses`
    /// - `ide` + `legacy`（默认）→ `ide`
    /// - 其它端点名原样返回。
    pub fn resolve_default_endpoint(&self) -> String {
        let endpoint = self.default_endpoint.trim();
        match endpoint {
            "cli" => {
                if self
                    .cli_protocol_version
                    .trim()
                    .eq_ignore_ascii_case("legacy")
                {
                    "cli".to_string()
                } else {
                    "cli-responses".to_string()
                }
            }
            "ide" => {
                if self
                    .ide_protocol_version
                    .trim()
                    .eq_ignore_ascii_case("responses")
                {
                    "ide-responses".to_string()
                } else {
                    "ide".to_string()
                }
            }
            other => other.to_string(),
        }
    }

    /// 该凭据当前是否处于 VM 槽位协议模式（槽位总开关开启且账号启用 VM）。
    pub fn uses_vm_cli_protocol(
        &self,
        credentials: &crate::kiro::model::credentials::KiroCredentials,
    ) -> bool {
        self.slots.enabled && credentials.is_vm_enabled()
    }

    /// 解析凭据实际使用的端点名。
    ///
    /// 普通凭据：显式 endpoint 优先，否则走全局默认端点。
    /// VM 凭据：槽位真实客户端是 kiro-cli 3.14.x（`/v1/responses`），因此无论全局或
    /// 凭据选择了 IDE 协议，直连路径都必须对齐 CLI 协议；显式选择 CLI legacy 时保留
    /// 该选择，其余情况固定 `cli-responses`。
    pub fn resolve_endpoint_for_credentials(
        &self,
        credentials: &crate::kiro::model::credentials::KiroCredentials,
    ) -> String {
        let selected = credentials
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|endpoint| !endpoint.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.resolve_default_endpoint());
        if self.uses_vm_cli_protocol(credentials) {
            return if matches!(selected.as_str(), "cli" | "cli-responses") {
                selected
            } else {
                crate::kiro::endpoint::responses::CLI_RESPONSES_ENDPOINT_NAME.to_string()
            };
        }
        selected
    }

    /// 解析凭据对外使用的上游协议身份（CLI/IDE 族与 wire 版本）。
    pub fn resolve_protocol_for_credentials(
        &self,
        credentials: &crate::kiro::model::credentials::KiroCredentials,
    ) -> crate::kiro::endpoint::KiroProtocol {
        let endpoint = self.resolve_endpoint_for_credentials(credentials);
        crate::kiro::endpoint::protocol_for_endpoint_name(&endpoint, credentials)
            .unwrap_or(crate::kiro::endpoint::KiroProtocol::IdeLegacy)
    }
}

fn default_kiro_version() -> String {
    crate::kiro::kiro_version::VERIFIED_IDE_CLIENT_VERSION.to_string()
}

fn default_system_version() -> String {
    match std::env::consts::OS {
        "macos" => "darwin#24.6.0".to_string(),
        "windows" => "win32#10.0.22631".to_string(),
        other => format!("{other}#unknown"),
    }
}

fn default_node_version() -> String {
    "22.22.0".to_string()
}

fn default_count_tokens_auth_type() -> String {
    "x-api-key".to_string()
}

fn default_tls_backend() -> TlsBackend {
    TlsBackend::Rustls
}

fn default_load_balancing_mode() -> String {
    "priority".to_string()
}

fn default_credential_transient_cooldown_secs() -> u64 {
    10
}

fn default_credential_rate_limit_cooldown_secs() -> u64 {
    30
}

fn default_credential_server_error_cooldown_secs() -> u64 {
    5
}

fn default_credential_network_error_cooldown_secs() -> u64 {
    5
}

fn default_credential_stream_error_cooldown_secs() -> u64 {
    5
}

fn default_credential_degrade_enabled() -> bool {
    true
}

fn default_empty_turn_error_status_code() -> u16 {
    502
}

fn default_empty_turn_retry_backoff_mode() -> String {
    "none".to_string()
}

fn default_empty_turn_retry_base_delay_ms() -> u64 {
    100
}

fn default_empty_turn_retry_max_delay_ms() -> u64 {
    2000
}

fn default_empty_turn_retry_jitter_percent() -> u32 {
    20
}

/// 5.0：两次空轮次（2.0 × 2 = 4.0）不够，三到四次之间就会触发。
///
/// 阈值必须和「N × 权重」留出余量，不能正好相等：累加基数按半衰期做时间衰减，
/// 三次失败之间只要隔几毫秒，2.0 × 3 就会算出 5.9999 而不是 6.0，
/// 阈值正好设成 6.0 时判定会时好时坏。这里取 5.0，留出 1.0 的余量。
fn default_credential_degrade_suspend_score() -> f64 {
    5.0
}

fn default_credential_degrade_half_life_secs() -> u64 {
    120
}

fn default_credential_degrade_success_decay() -> f64 {
    0.5
}

fn default_credential_degrade_resume_ratio() -> f64 {
    0.4
}

fn default_credential_degrade_probe_percent() -> u32 {
    2
}

fn default_credential_degrade_empty_turn_weight() -> f64 {
    2.0
}

fn default_credential_degrade_stream_weight() -> f64 {
    1.0
}

fn default_credential_protocol_error_cooldown_secs() -> u64 {
    10
}

fn default_credential_auth_error_cooldown_secs() -> u64 {
    10
}

fn default_credential_cooldown_backoff_multiplier() -> f64 {
    2.0
}

fn default_credential_cooldown_jitter_percent() -> u32 {
    20
}

fn default_credential_probation_secs() -> u64 {
    30
}

fn default_credential_max_cooldown_secs() -> u64 {
    300
}

fn default_credential_rpm() -> Option<u32> {
    Some(100)
}

fn default_credential_max_concurrent_requests() -> u32 {
    30
}

fn default_credential_info_refresh_concurrency() -> u32 {
    3
}

fn default_credential_dispatch_max_wait_secs() -> u64 {
    5
}

fn default_kiro_upstream_response_timeout_secs() -> u64 {
    180
}

fn default_kiro_upstream_stream_idle_timeout_secs() -> u64 {
    180
}

pub const DEFAULT_KIRO_UPSTREAM_STREAM_MAX_DURATION_SECS: u64 = 3600;
pub const KIRO_UPSTREAM_STREAM_MAX_DURATION_MAX_SECS: u64 = 86_400;

fn default_kiro_upstream_stream_max_duration_secs() -> u64 {
    DEFAULT_KIRO_UPSTREAM_STREAM_MAX_DURATION_SECS
}

pub const STREAM_PRE_OUTPUT_HOLD_MAX_SECS: u64 = 180;
pub const STREAM_FIRST_OUTPUT_TIMEOUT_MAX_SECS: u64 = 3600;

fn default_credential_auto_heal_min_interval_secs() -> u64 {
    300
}

fn default_credential_auto_heal_max_consecutive_rounds() -> u32 {
    5
}

fn default_stream_pre_output_hold_secs() -> u64 {
    15
}

fn default_stream_first_output_timeout_secs() -> u64 {
    // Off by default: slow first outputs (opus-5.5 p99 ~140s) are legitimate, and the hold
    // window plus keepalive already keep the client connection alive.
    0
}

pub const STREAM_KEEPALIVE_INTERVAL_MIN_SECS: u64 = 1;
pub const STREAM_KEEPALIVE_INTERVAL_MAX_SECS: u64 = 300;

/// 默认 5 秒；`KIRO_STREAM_KEEPALIVE_INTERVAL_SECS` 仍可作为未配置时的默认值。
fn default_stream_keepalive_interval_secs() -> u64 {
    std::env::var("KIRO_STREAM_KEEPALIVE_INTERVAL_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| {
            (STREAM_KEEPALIVE_INTERVAL_MIN_SECS..=STREAM_KEEPALIVE_INTERVAL_MAX_SECS)
                .contains(value)
        })
        .unwrap_or(5)
}

fn default_kiro_upstream_stream_retry_enabled() -> bool {
    true
}

fn default_account_protection_jitter_min_ms() -> u64 {
    30
}

fn default_account_protection_jitter_max_ms() -> u64 {
    400
}

/// Default cap on ordinary pre-output upstream attempts, first call included.
/// Usage-only turns use a separate cap.
pub(crate) const DEFAULT_KIRO_UPSTREAM_STREAM_RETRY_MAX_ATTEMPTS: u32 = 6;

fn default_kiro_upstream_stream_retry_max_attempts() -> u32 {
    DEFAULT_KIRO_UPSTREAM_STREAM_RETRY_MAX_ATTEMPTS
}

/// Default cap for usage-only pre-output attempts, first call included.
pub(crate) const DEFAULT_KIRO_UPSTREAM_USAGE_ONLY_RETRY_MAX_ATTEMPTS: u32 = 2;

fn default_kiro_upstream_usage_only_retry_max_attempts() -> u32 {
    DEFAULT_KIRO_UPSTREAM_USAGE_ONLY_RETRY_MAX_ATTEMPTS
}

/// 狂暴模式轮数上限。
///
/// 总尝试量是 `账号数 × region数 × 轮数`，放开轮数会让单个下游请求打出成百上千次
/// 上游调用。管理端校验与运行时 clamp 共用此常量，避免两处阈值漂移。
pub const MAX_LOCAL_BERSERK_ROUNDS: u32 = 10;

/// 狂暴模式跨轮间隔上限 60s：sleep 期间并发 lease 仍被占用，不能无限拉长。
pub const MAX_LOCAL_BERSERK_ROUND_DELAY_MS: u64 = 60_000;

/// 狂暴模式默认轮换 1 轮：开启后至少完整遍历一遍 `账号 × region`。
pub(crate) fn default_local_berserk_max_rounds() -> u32 {
    1
}

/// 狂暴模式跨轮退避默认 1s。
///
/// 对齐 kiro-rs-main `retry_delay_throttle` 的 1s 基线：429 是账号级速率配额
/// 耗尽，一轮全部失败后需要给配额留出恢复窗口，否则只会反复撞墙持续触顶。
/// 同一轮内切换账号不使用该退避（不同账号不共享配额）。
pub(crate) fn default_local_berserk_round_delay_ms() -> u64 {
    1_000
}

pub(crate) fn default_inference_upstream_max_attempts() -> u32 {
    4
}

pub(crate) fn default_auxiliary_upstream_max_attempts() -> u32 {
    2
}

pub(crate) fn default_auxiliary_upstream_max_concurrent_requests() -> u32 {
    DEFAULT_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS
}

pub(crate) fn default_token_refresh_max_rpm() -> u32 {
    DEFAULT_TOKEN_REFRESH_MAX_RPM
}

pub(crate) fn default_token_refresh_burst() -> u32 {
    DEFAULT_TOKEN_REFRESH_BURST
}

pub(crate) fn default_token_refresh_background_enabled() -> bool {
    DEFAULT_TOKEN_REFRESH_BACKGROUND_ENABLED
}

pub(crate) fn default_token_refresh_background_interval_secs() -> u64 {
    DEFAULT_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS
}

pub(crate) fn default_token_refresh_background_lead_secs() -> u64 {
    DEFAULT_TOKEN_REFRESH_BACKGROUND_LEAD_SECS
}

pub(crate) fn default_token_refresh_background_jitter_max_secs() -> u64 {
    DEFAULT_TOKEN_REFRESH_BACKGROUND_JITTER_MAX_SECS
}

pub(crate) fn default_scheduling_jitter_factor() -> f64 {
    0.1
}

fn default_slots_docker_socket() -> String {
    "/var/run/docker.sock".to_string()
}
fn default_slots_socket_dir() -> String {
    "/run/kiro/slots".to_string()
}
fn default_slots_state_dir() -> String {
    "/var/lib/kiro-rs/slots".to_string()
}
fn default_slots_image_repo() -> String {
    "ghcr.io/2ue/kiro-slot-base".to_string()
}
fn default_slots_image_tag() -> String {
    "3.14.0".to_string()
}
fn default_slots_kiro_cli_version() -> String {
    "3.14.0".to_string()
}
fn default_slots_daemon_engine() -> String {
    "acp".to_string()
}
fn default_slots_true() -> bool {
    true
}
fn default_slots_key_label() -> String {
    "kiro-slot".to_string()
}
fn default_slots_max_slots() -> usize {
    64
}
fn default_slots_health_interval_secs() -> u64 {
    30
}
fn default_slots_health_failure_threshold() -> u32 {
    3
}
fn default_slots_reconcile_interval_secs() -> u64 {
    15
}
fn default_slots_start_burst_limit() -> u32 {
    1
}
fn default_slots_request_timeout_secs() -> u64 {
    300
}
fn default_slots_max_concurrent_per_slot() -> u32 {
    1
}
fn default_slots_network_prefix() -> String {
    "kiro-slot-net".to_string()
}
fn default_slots_network_pool() -> String {
    "10.64.0.0/10".to_string()
}
fn is_valid_slots_network_pool(value: &str) -> bool {
    let Some((addr, prefix)) = value.trim().split_once('/') else {
        return false;
    };
    let Ok(addr) = addr.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    if !(8..=24).contains(&prefix) {
        return false;
    }
    let bits = u32::from(addr);
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    bits & mask == bits
}
fn default_slots_session_ttl_secs() -> u64 {
    21_600
}
fn default_slots_key_rotation_days() -> u64 {
    30
}

pub(crate) fn default_fleet_risk_breaker_window_secs() -> u64 {
    3_600
}

pub(crate) fn default_fleet_risk_breaker_min_incidents() -> u32 {
    5
}

pub(crate) fn default_fleet_risk_breaker_account_divisor() -> u32 {
    10
}

pub(crate) fn default_inventory_renew_min_interval_secs() -> u64 {
    DEFAULT_INVENTORY_RENEW_MIN_INTERVAL_SECS
}

pub(crate) fn default_inventory_renew_max_per_pass() -> u32 {
    DEFAULT_INVENTORY_RENEW_MAX_PER_PASS
}

fn default_credential_in_flight_lease_max_secs() -> u64 {
    900
}

fn default_dispatch_global_max_concurrent_requests() -> u32 {
    512
}

fn default_dispatch_max_queued_requests() -> u32 {
    30
}

fn default_weighted_capacity_unit() -> u32 {
    1
}

fn default_weighted_capacity_max_units() -> u32 {
    8
}

fn default_weighted_capacity_tiers() -> Vec<WeightedCapacityTier> {
    vec![
        WeightedCapacityTier {
            min_tokens: 0,
            units: 1,
        },
        WeightedCapacityTier {
            min_tokens: 100_000,
            units: 2,
        },
        WeightedCapacityTier {
            min_tokens: 300_000,
            units: 4,
        },
        WeightedCapacityTier {
            min_tokens: 700_000,
            units: 8,
        },
    ]
}

fn default_credential_warmup_requests() -> u32 {
    3
}

fn default_credential_warmup_selection_percent() -> u32 {
    5
}

fn default_credential_warmup_max_selection_percent() -> u32 {
    50
}

fn default_scheduler_error_ewma_alpha() -> f64 {
    0.2
}

fn default_scheduler_priority_weight() -> f64 {
    1.0
}

fn default_scheduler_load_weight() -> f64 {
    100.0
}

fn default_scheduler_error_weight() -> f64 {
    100.0
}

fn default_scheduler_latency_weight() -> f64 {
    0.01
}

fn default_scheduler_probation_weight() -> f64 {
    50.0
}

fn default_scheduler_selection_pressure_weight() -> f64 {
    25.0
}

fn default_scheduler_total_selection_weight() -> f64 {
    0.0
}

fn default_scheduler_top_k() -> u32 {
    3
}

fn default_selection_failure_sample_limit() -> usize {
    20
}

fn default_selection_failure_record_enabled() -> bool {
    true
}

fn default_payload_shaping_enabled() -> bool {
    true
}

fn default_historical_tool_result_max_chars() -> usize {
    8_000
}

fn default_historical_tool_result_head_lines() -> usize {
    80
}

fn default_historical_tool_result_tail_lines() -> usize {
    40
}

fn default_tool_definitions_budget_bytes() -> usize {
    20_000
}

fn default_tool_description_max_chars() -> usize {
    4_000
}

fn default_tool_schema_annotation_max_chars() -> usize {
    1_000
}

fn default_web_fetch_body_max_chars() -> usize {
    12_000
}

fn default_current_tool_result_max_chars() -> usize {
    80_000
}

fn default_current_user_content_max_chars() -> usize {
    120_000
}

fn default_current_document_max_chars() -> usize {
    80_000
}

fn default_current_images_max_bytes() -> usize {
    180_000
}

fn default_payload_guard_enabled() -> bool {
    true
}

fn default_missing_max_tokens_value() -> i32 {
    DEFAULT_MISSING_MAX_TOKENS_VALUE
}

fn default_payload_guard_mode() -> PayloadGuardMode {
    PayloadGuardMode::OnTooLong
}

fn default_payload_guard_max_bytes() -> usize {
    450 * 1024
}

fn default_payload_guard_kiro_max_weight() -> usize {
    KIRO_DEFAULT_MAX_PAYLOAD_WEIGHT
}

fn default_payload_guard_safety_margin_bytes() -> usize {
    32 * 1024
}

fn default_payload_guard_trim_history() -> bool {
    true
}

fn default_payload_guard_external_enabled() -> bool {
    true
}

fn default_kiro_cache_point_enabled() -> bool {
    false
}

fn default_kiro_cache_point_tools_only() -> bool {
    true
}

fn default_kiro_cache_point_record_plan() -> bool {
    true
}

fn default_compat_profile() -> CompatProfile {
    CompatProfile::ClaudeCode
}

fn default_kiro_agent_mode_strategy() -> KiroAgentModeStrategy {
    KiroAgentModeStrategy::Vibe
}

fn default_model_resolution_mode() -> ModelResolutionMode {
    ModelResolutionMode::Compatible
}

fn default_extract_thinking() -> bool {
    true
}

fn default_true() -> bool {
    true
}

fn default_prompt_cache_target_read_ratio() -> f64 {
    0.98
}

fn default_cache_hit_target_ratio() -> f64 {
    0.9
}

fn default_cache_hit_ratio_jitter() -> f64 {
    0.04
}

fn default_cache_hit_min_tokens() -> i32 {
    1024
}

fn default_cache_hit_min_cost_ratio() -> f64 {
    1.0
}

fn default_kiro_rs_tool_coverage_ratio() -> f64 {
    1.0
}

fn default_kiro_rs_tool_reported_input_min_tokens() -> i32 {
    32
}

fn default_kiro_rs_tool_reported_input_max_tokens() -> i32 {
    4_096
}

fn default_stable_segment_coverage_ratio() -> f64 {
    0.90
}

fn default_stable_segment_max_coverage_tokens() -> i32 {
    120_000
}

fn default_stable_segment_min_total_input_tokens() -> i32 {
    4_096
}

fn default_stable_segment_min_segment_tokens() -> i32 {
    1_024
}

fn default_stable_segment_max_new_creation_tokens_per_request() -> i32 {
    30_000
}

fn default_stable_segment_history_message_limit() -> usize {
    40
}

fn default_stable_segment_default_ttl_secs() -> u64 {
    300
}

fn default_stable_segment_extended_ttl_secs() -> u64 {
    3_600
}

fn default_stable_segment_reported_input_min_tokens() -> i32 {
    32
}

fn default_stable_segment_reported_input_max_tokens() -> i32 {
    256
}

fn default_stable_segment_token_scale() -> f64 {
    1.0
}

fn default_prompt_cache_token_scale() -> f64 {
    1.6
}

fn default_prompt_cache_max_simulated_input_tokens() -> i32 {
    300_000
}

fn default_prompt_cache_cap_jitter_min_tokens() -> i32 {
    12_000
}

fn default_prompt_cache_cap_jitter_max_tokens() -> i32 {
    24_000
}

fn default_prompt_cache_scale_min_input_tokens() -> i32 {
    20_000
}

fn default_prompt_cache_creation_min_successes_between() -> u32 {
    3
}

fn default_prompt_cache_creation_min_interval_secs() -> u64 {
    60
}

fn default_prompt_cache_creation_min_delta_tokens() -> i32 {
    12_000
}

fn default_prompt_cache_creation_max_tokens_per_event() -> i32 {
    30_000
}

fn default_prompt_cache_creation_budget_window_secs() -> u64 {
    300
}

fn default_prompt_cache_creation_max_tokens_per_window() -> i32 {
    120_000
}

fn default_prompt_cache_creation_expire_after_idle_secs() -> u64 {
    3_600
}

fn default_prompt_cache_max_entries_per_account() -> usize {
    200
}

fn default_prompt_cache_max_entries_global() -> usize {
    20_000
}

fn default_prompt_cache_entry_ttl_secs() -> u64 {
    86_400
}

fn default_prompt_cache_estimated_bytes_limit() -> u64 {
    256 * 1024 * 1024
}

fn default_usage_record_limit() -> usize {
    5000
}

fn default_tool_format_debug_enabled() -> bool {
    true
}

fn default_tool_format_debug_dir() -> String {
    "logs/tool-format-debug".to_string()
}

fn default_tool_format_debug_channel_capacity() -> usize {
    128
}

fn default_tool_format_debug_max_record_bytes() -> usize {
    512 * 1024
}

fn default_tool_format_debug_max_samples_per_kind() -> usize {
    5
}

fn default_tool_format_debug_window_secs() -> u64 {
    600
}

fn default_tool_format_debug_max_records_per_fingerprint() -> u32 {
    3
}

fn default_tool_format_debug_max_records_per_group() -> u32 {
    20
}

fn default_tool_format_debug_max_records_global() -> u32 {
    200
}

fn default_tool_format_debug_max_string_bytes() -> usize {
    256
}

fn default_tool_format_debug_capture_request_body() -> bool {
    true
}

fn default_tool_format_debug_max_request_body_bytes() -> usize {
    384 * 1024
}

fn default_tool_format_debug_max_request_body_records_per_window() -> u32 {
    20
}

fn default_tool_format_debug_roll_interval_secs() -> u64 {
    30 * 60
}

fn default_tool_format_debug_max_file_bytes() -> u64 {
    100 * 1024 * 1024
}

fn normalize_tool_format_debug_request_body_bytes(value: usize) -> usize {
    if value == 0 {
        0
    } else {
        value.clamp(1024, 2 * 1024 * 1024)
    }
}

fn normalize_tool_format_debug_max_file_bytes(value: u64) -> u64 {
    if value == 0 {
        default_tool_format_debug_max_file_bytes()
    } else {
        value.clamp(1024 * 1024, 1024 * 1024 * 1024)
    }
}

fn default_high_cache_threshold() -> i32 {
    10_000
}

fn default_endpoint() -> String {
    crate::kiro::endpoint::cli::CLI_ENDPOINT_NAME.to_string()
}

fn default_cli_protocol_version() -> String {
    "responses".to_string()
}

fn default_ide_protocol_version() -> String {
    "legacy".to_string()
}

fn default_expose_proxy_warnings() -> bool {
    false
}

pub const MIN_AUDIT_LOG_RETENTION_DAYS: u32 = 1;
pub const MAX_AUDIT_LOG_RETENTION_DAYS: u32 = 3650;

fn default_audit_log_retention_days() -> u32 {
    15
}

fn default_local_pool_circuit_window_secs() -> u64 {
    300
}

fn default_local_pool_circuit_open_after_failures() -> u32 {
    5
}

fn default_local_pool_circuit_require_distinct_credentials() -> u32 {
    5
}

fn default_local_pool_circuit_min_ratio_percent() -> u32 {
    30
}

fn default_local_pool_circuit_half_open_probes() -> u32 {
    3
}

fn default_local_pool_circuit_open_secs() -> u64 {
    30
}

fn default_external_pool_auto_disable_failure_threshold() -> u32 {
    1
}

fn default_external_pool_auto_disable_window_secs() -> u64 {
    60
}

fn default_external_pool_global_max_concurrent_requests() -> u32 {
    512
}

fn default_external_pool_max_queued_requests() -> u32 {
    10
}

fn default_external_pool_dispatch_max_wait_secs() -> u64 {
    5
}

fn default_external_pool_retry_max_attempts() -> u32 {
    3
}

fn default_external_pool_retry_status_codes() -> Vec<u16> {
    // 500 is treated as the default 5xx family retry guard by retry_pipeline.
    // 404 is included because some upstreams surface model-unavailable and
    // invalid-model failures as exact Not Found responses.
    vec![404, 408, 425, 429, 500, 502, 503, 504, 529]
}

fn default_external_pool_same_pool_retry_count() -> u32 {
    1
}

fn default_external_pool_same_pool_retry_status_codes() -> Vec<u16> {
    // 500 is treated as the default 5xx family retry guard by retry_pipeline.
    vec![408, 425, 429, 500, 502, 503, 504, 529]
}

fn default_external_pool_same_pool_retry_delay_ms() -> u64 {
    500
}

fn default_external_pool_quality_aware_scheduling_enabled() -> bool {
    // This feature changes scheduling decisions and performs background Redis
    // sampling. Keep upgrades backwards-compatible unless an operator opts in.
    false
}

fn default_external_pool_quality_ewma_alpha() -> f64 {
    // 有效窗口约为最近 10 个请求：足够快地跟上真实劣化，
    // 又不会被单次抖动带偏。
    0.2
}

fn default_external_pool_quality_sample_ttl_secs() -> u64 {
    600
}

fn default_external_pool_quality_min_samples() -> u64 {
    5
}

fn default_external_pool_quality_priority_weight() -> f64 {
    1.0
}

fn default_external_pool_quality_load_weight() -> f64 {
    100.0
}

fn default_external_pool_quality_error_weight() -> f64 {
    // 失败率 0→30% 贡献 30 分，约等于 30 级优先级差或 3 倍中位数首字延迟，
    // 保证"报错多"的判断优先级天然高于"首字慢"。
    100.0
}

fn default_external_pool_quality_latency_weight() -> f64 {
    // 相对值制：候选集中位数为 1.0。慢一倍（2.0）贡献 10 分。
    10.0
}

fn default_external_pool_quality_probation_weight() -> f64 {
    50.0
}

fn default_external_pool_quality_top_k() -> u32 {
    3
}

fn default_external_pool_degrade_window_secs() -> u64 {
    120
}

fn default_external_pool_degrade_error_rate_threshold() -> f64 {
    0.5
}

fn default_external_pool_degrade_probation_secs() -> u64 {
    180
}

fn default_external_pool_max_probation_secs() -> u64 {
    900
}

fn default_external_pool_probe_share_percent() -> u32 {
    5
}

fn default_external_pool_recovery_ramp_secs() -> u64 {
    60
}

fn default_external_pool_transient_failure_priority_penalty() -> u32 {
    20
}

fn default_external_pool_transient_failure_cooldown_threshold() -> u32 {
    0
}

fn default_external_pool_max_input_tokens() -> i32 {
    1_000_000
}

fn default_external_pool_local_rescue_max_wait_secs() -> u64 {
    15
}

fn default_external_pool_rate_limit_cooldown_secs() -> u64 {
    30
}

fn default_external_pool_server_error_cooldown_secs() -> u64 {
    10
}

fn default_external_pool_network_error_cooldown_secs() -> u64 {
    10
}

fn default_external_pool_protocol_error_cooldown_secs() -> u64 {
    10
}

fn default_external_pool_model_unavailable_cooldown_secs() -> u64 {
    10
}

fn default_external_pool_request_timeout_secs() -> u64 {
    180
}

fn default_external_pool_stream_idle_timeout_secs() -> u64 {
    180
}

fn default_external_pool_stream_first_output_timeout_secs() -> u64 {
    120
}

fn default_external_pool_stream_pre_output_retry_enabled() -> bool {
    true
}

fn default_external_pool_usage_projection_uplift_percent() -> u32 {
    25
}

fn default_external_pool_usage_projection_cost_floor_margin_percent() -> u32 {
    10
}

fn default_external_pool_usage_debug_dir() -> String {
    "/tmp/kiro-rs/external-pool-usage-debug".to_string()
}

fn default_external_pool_usage_debug_max_body_bytes() -> u32 {
    8 * 1024
}

fn default_external_pool_usage_debug_max_files() -> u32 {
    1_000
}

fn default_external_pool_wire_debug_dir() -> String {
    "/tmp/kiro-rs/external-pool-wire-debug".to_string()
}

fn default_external_pool_wire_debug_max_body_bytes() -> u32 {
    8 * 1024
}

fn default_external_pool_wire_debug_max_files() -> u32 {
    1_000
}

fn default_postgres_max_connections() -> u32 {
    10
}

fn default_postgres_usage_max_connections() -> u32 {
    4
}

fn default_redis_key_prefix() -> String {
    "kiro_rs:local".to_string()
}

fn default_observability_redis_key_prefix() -> String {
    "kiro_rs:observability".to_string()
}

fn default_reported_usage_normal_max_multiplier() -> f64 {
    1.1
}

pub(crate) fn default_final_cache_read_max_tokens() -> i32 {
    700_000
}

fn default_final_cache_creation_max_tokens() -> i32 {
    400_000
}

fn default_reported_usage_final_cache_creation_jitter_min_tokens() -> i32 {
    20_000
}

fn default_reported_usage_final_cache_creation_jitter_max_tokens() -> i32 {
    45_000
}

fn default_reported_usage_output_uplift_min_tokens() -> i32 {
    1_000
}

fn default_reported_usage_output_uplift_percent() -> u32 {
    50
}

fn default_reported_usage_final_output_max_tokens() -> i32 {
    200_000
}

fn default_reported_usage_final_output_jitter_min_tokens() -> i32 {
    5_000
}

fn default_reported_usage_final_output_jitter_max_tokens() -> i32 {
    12_000
}

fn normalize_reported_usage_normal_max_multiplier(value: f64) -> f64 {
    if value.is_finite() && value >= 1.0 {
        value.min(10.0)
    } else {
        default_reported_usage_normal_max_multiplier()
    }
}

pub(crate) fn normalize_reported_usage_path_prefix(prefix: &str) -> Option<String> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };
    let normalized = with_slash.trim_end_matches('/').to_string();
    Some(if normalized.is_empty() {
        "/".to_string()
    } else {
        normalized
    })
}

pub(crate) fn reported_usage_path_matches(prefix: &str, path: &str) -> bool {
    if prefix == "/" {
        return true;
    }
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn normalize_defined_cache_route(route: &str) -> Option<String> {
    let trimmed = route.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };
    let normalized = with_slash.trim_end_matches('/').to_ascii_lowercase();
    let name = normalized.strip_prefix("/dfcache/")?;
    if name.is_empty()
        || name.contains('/')
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(format!("/dfcache/{name}"))
}

pub fn normalize_defined_cache_routes(routes: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    routes
        .iter()
        .filter_map(|route| normalize_defined_cache_route(route))
        .filter(|route| seen.insert(route.clone()))
        .collect()
}

pub(crate) fn normalize_route_rule(rule: &str) -> Option<String> {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "*" {
        return Some("*".to_string());
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    let normalized = with_slash.trim_end_matches('/').to_ascii_lowercase();
    Some(if normalized.is_empty() {
        "/".to_string()
    } else {
        normalized
    })
}

pub(crate) fn normalize_route_rules(rules: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    rules
        .iter()
        .filter_map(|rule| normalize_route_rule(rule))
        .filter(|rule| seen.insert(rule.clone()))
        .collect()
}

pub(crate) fn route_rule_matches(rule: &str, endpoint: &str) -> bool {
    let Some(rule) = normalize_route_rule(rule) else {
        return false;
    };
    if rule == "*" {
        return true;
    }
    let endpoint = endpoint.trim().to_ascii_lowercase();
    if endpoint == rule {
        return true;
    }
    let Some(rest) = endpoint.strip_prefix(&rule) else {
        return false;
    };
    rule.ends_with('/') || rest.starts_with('/')
}

fn normalize_request_api_keys(keys: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<String> {
    let mut normalized = Vec::new();
    for key in keys {
        let key = key.as_ref().trim();
        if key.is_empty() || normalized.iter().any(|existing| existing == key) {
            continue;
        }
        normalized.push(key.to_string());
    }
    normalized
}

/// 订阅等级 → 允许模型列表。
pub type SubscriptionModelLists = BTreeMap<String, SubscriptionModelList>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_multiplier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<i32>,
}

impl SubscriptionModelMetadata {
    pub fn from_kiro(model: &crate::kiro::model::available_models::KiroAvailableModel) -> Self {
        Self {
            wire_model_id: Some(model.model_id.trim().to_string()),
            rate_multiplier: model
                .rate_multiplier
                .filter(|rate| rate.is_finite() && *rate >= 0.0)
                .map(|rate| rate.to_string()),
            rate_unit: model.rate_unit.clone(),
            max_input_tokens: model
                .token_limits
                .as_ref()
                .and_then(|limits| limits.max_input_tokens)
                .filter(|tokens| *tokens > 0),
        }
    }
}

/// 一个订阅等级允许的模型列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelList {
    #[serde(deserialize_with = "deserialize_model_ids")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, SubscriptionModelMetadata>,
    /// `auto`：从该等级的账号自动获取；`manual`：在管理页手动设置或手动同步。
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// 自动获取时用的账号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_credential_id: Option<u64>,
}

fn deserialize_model_ids<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let models = Vec::<String>::deserialize(deserializer)?;
    Ok(crate::model::model_support::normalize_supported_models(
        models,
    ))
}

impl Default for Config {
    fn default() -> Self {
        Self {
            runtime_config_migration_version: CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION,
            postgres: PostgresConfig::default(),
            redis: RedisConfig::default(),
            observability_redis: default_observability_redis_config(),
            host: default_host(),
            port: default_port(),
            region: default_region(),
            auth_region: None,
            api_region: None,
            kiro_version: default_kiro_version(),
            kiro_version_request_snapshot: None,
            kiro_version_auto_sync_enabled: false,
            kiro_version_legacy_auto_sync_migration: false,
            kiro_runtime_domain_enabled: false,
            machine_id: None,
            global_machine_id_fallback_enabled: false,
            api_key: None,
            api_keys: Vec::new(),
            system_version: default_system_version(),
            node_version: default_node_version(),
            profile_self_consistency_enabled: false,
            tls_backend: default_tls_backend(),
            count_tokens_api_url: None,
            count_tokens_api_key: None,
            count_tokens_auth_type: default_count_tokens_auth_type(),
            proxy_url: None,
            proxy_username: None,
            proxy_password: None,
            admin_api_key: None,
            request_admission: RequestAdmissionConfig::default(),
            request_api_key_policies: Vec::new(),
            credential_rpm: default_credential_rpm(),
            credential_max_concurrent_requests: default_credential_max_concurrent_requests(),
            scheduling_jitter: SchedulingJitterConfig::default(),
            credential_info_refresh_concurrency: default_credential_info_refresh_concurrency(),
            kiro_credit_unit_price_usd: None,
            credential_transient_cooldown_secs: default_credential_transient_cooldown_secs(),
            credential_rate_limit_cooldown_secs: default_credential_rate_limit_cooldown_secs(),
            credential_server_error_cooldown_secs: default_credential_server_error_cooldown_secs(),
            credential_network_error_cooldown_secs: default_credential_network_error_cooldown_secs(
            ),
            credential_stream_error_cooldown_secs: default_credential_stream_error_cooldown_secs(),
            credential_empty_turn_cooldown_enabled: false,
            refusal_protection: Default::default(),
            credential_upstream_failure_cooldown_enabled: false,
            credential_degrade_enabled: default_credential_degrade_enabled(),
            empty_turn_error_status_code: default_empty_turn_error_status_code(),
            empty_response_policy: Default::default(),
            empty_turn_retry_backoff_mode: default_empty_turn_retry_backoff_mode(),
            empty_turn_retry_base_delay_ms: default_empty_turn_retry_base_delay_ms(),
            empty_turn_retry_max_delay_ms: default_empty_turn_retry_max_delay_ms(),
            empty_turn_retry_jitter_percent: default_empty_turn_retry_jitter_percent(),
            credential_degrade_suspend_score: default_credential_degrade_suspend_score(),
            credential_degrade_half_life_secs: default_credential_degrade_half_life_secs(),
            credential_degrade_success_decay: default_credential_degrade_success_decay(),
            credential_degrade_resume_ratio: default_credential_degrade_resume_ratio(),
            credential_degrade_probe_percent: default_credential_degrade_probe_percent(),
            credential_degrade_empty_turn_weight: default_credential_degrade_empty_turn_weight(),
            credential_degrade_stream_weight: default_credential_degrade_stream_weight(),
            credential_auto_heal_min_interval_secs: default_credential_auto_heal_min_interval_secs(
            ),
            credential_auto_heal_max_consecutive_rounds:
                default_credential_auto_heal_max_consecutive_rounds(),
            credential_protocol_error_cooldown_secs:
                default_credential_protocol_error_cooldown_secs(),
            credential_auth_error_cooldown_secs: default_credential_auth_error_cooldown_secs(),
            credential_cooldown_backoff_multiplier: default_credential_cooldown_backoff_multiplier(
            ),
            credential_cooldown_jitter_percent: default_credential_cooldown_jitter_percent(),
            credential_probation_secs: default_credential_probation_secs(),
            credential_max_cooldown_secs: default_credential_max_cooldown_secs(),
            credential_dispatch_max_wait_secs: default_credential_dispatch_max_wait_secs(),
            credential_session_max_concurrent_requests: 0,
            kiro_upstream_response_timeout_secs: default_kiro_upstream_response_timeout_secs(),
            kiro_upstream_stream_idle_timeout_secs: default_kiro_upstream_stream_idle_timeout_secs(
            ),
            kiro_upstream_stream_max_duration_secs: default_kiro_upstream_stream_max_duration_secs(
            ),
            stream_keepalive_interval_secs: default_stream_keepalive_interval_secs(),
            stream_pre_output_hold_secs: default_stream_pre_output_hold_secs(),
            stream_first_output_timeout_secs: default_stream_first_output_timeout_secs(),
            kiro_upstream_stream_retry_enabled: default_kiro_upstream_stream_retry_enabled(),
            kiro_upstream_stream_retry_max_attempts:
                default_kiro_upstream_stream_retry_max_attempts(),
            kiro_upstream_usage_only_retry_max_attempts:
                default_kiro_upstream_usage_only_retry_max_attempts(),
            inference_upstream_max_attempts: default_inference_upstream_max_attempts(),
            inference_first_output_timeout_secs: 0,
            auxiliary_upstream_max_attempts: default_auxiliary_upstream_max_attempts(),
            auxiliary_upstream_max_concurrent_requests:
                default_auxiliary_upstream_max_concurrent_requests(),
            token_refresh_max_rpm: default_token_refresh_max_rpm(),
            token_refresh_burst: default_token_refresh_burst(),
            token_refresh_background_enabled: default_token_refresh_background_enabled(),
            token_refresh_background_interval_secs: default_token_refresh_background_interval_secs(
            ),
            token_refresh_background_lead_secs: default_token_refresh_background_lead_secs(),
            token_refresh_background_jitter_enabled: false,
            token_refresh_background_jitter_max_secs:
                default_token_refresh_background_jitter_max_secs(),
            inventory_renew_min_interval_secs: default_inventory_renew_min_interval_secs(),
            inventory_renew_max_per_pass: default_inventory_renew_max_per_pass(),
            kiro_upstream_stream_retry_on_idle_timeout: true,
            kiro_upstream_stream_retry_on_read_error: true,
            kiro_upstream_stream_retry_on_status_error: true,
            kiro_upstream_base_url: None,
            credential_retry_max_attempts: 0,
            credential_prompt_logic_retry_enabled: false,
            credential_prompt_logic_retry_max_attempts: 0,
            kiro_upstream_region_rotation_enabled: false,
            kiro_region_profile_arn_mismatch_allowed: false,
            local_berserk_mode_enabled: false,
            local_berserk_max_rounds: default_local_berserk_max_rounds(),
            local_berserk_round_delay_ms: default_local_berserk_round_delay_ms(),
            account_protection_enabled: true,
            account_protection_session_sticky_enabled: true,
            account_protection_request_jitter_enabled: false,
            account_protection_request_jitter_min_ms: default_account_protection_jitter_min_ms(),
            account_protection_request_jitter_max_ms: default_account_protection_jitter_max_ms(),
            strip_system_reminders_enabled: false,
            credential_in_flight_lease_max_secs: default_credential_in_flight_lease_max_secs(),
            dispatch_global_max_concurrent_requests:
                default_dispatch_global_max_concurrent_requests(),
            dispatch_max_queued_requests: default_dispatch_max_queued_requests(),
            weighted_capacity: WeightedCapacityConfig::default(),
            credential_warmup_requests: default_credential_warmup_requests(),
            credential_warmup_selection_percent: default_credential_warmup_selection_percent(),
            credential_warmup_max_selection_percent:
                default_credential_warmup_max_selection_percent(),
            compression: CompressionConfig::default(),
            image_processing: ImageProcessingConfig::default(),
            body_conversion: BodyConversionConfig::default(),
            prompt_injection: PromptInjectionConfig::default(),
            route_features: RouteFeaturesConfig::default(),
            claude_models_only: false,
            attribution_clean: false,
            subscription_model_lists: BTreeMap::new(),
            prompt_steering: None,
            missing_max_tokens: MissingMaxTokensConfig::default(),
            local_request_compat: LocalRequestCompatConfig::default(),
            payload_shaping: PayloadShapingConfig::default(),
            payload_guard_enabled: default_payload_guard_enabled(),
            payload_guard_mode: default_payload_guard_mode(),
            payload_too_long_handling: PayloadTooLongHandling::default(),
            payload_guard_max_bytes: default_payload_guard_max_bytes(),
            payload_guard_kiro_max_weight: default_payload_guard_kiro_max_weight(),
            payload_guard_safety_margin_bytes: default_payload_guard_safety_margin_bytes(),
            payload_guard_trim_history: default_payload_guard_trim_history(),
            payload_guard_external_enabled: default_payload_guard_external_enabled(),
            kiro_cache_point_enabled: default_kiro_cache_point_enabled(),
            kiro_cache_point_tools_only: default_kiro_cache_point_tools_only(),
            kiro_cache_point_record_plan: default_kiro_cache_point_record_plan(),
            load_balancing_mode: default_load_balancing_mode(),
            scheduler_error_ewma_alpha: default_scheduler_error_ewma_alpha(),
            scheduler_priority_weight: default_scheduler_priority_weight(),
            scheduler_load_weight: default_scheduler_load_weight(),
            scheduler_error_weight: default_scheduler_error_weight(),
            scheduler_latency_weight: default_scheduler_latency_weight(),
            scheduler_probation_weight: default_scheduler_probation_weight(),
            scheduler_selection_pressure_weight: default_scheduler_selection_pressure_weight(),
            scheduler_total_selection_weight: default_scheduler_total_selection_weight(),
            scheduler_top_k: default_scheduler_top_k(),
            selection_failure_sample_limit: default_selection_failure_sample_limit(),
            selection_failure_record_enabled: default_selection_failure_record_enabled(),
            compat_profile: default_compat_profile(),
            kiro_agent_mode_strategy: default_kiro_agent_mode_strategy(),
            model_resolution_mode: default_model_resolution_mode(),
            model_mapping: ModelMappingConfig::default(),
            forced_model_mapping: Default::default(),
            extract_thinking: default_extract_thinking(),
            force_hide_thinking: false,
            reasoning_extraction_guard: ReasoningExtractionGuard::default(),
            request_screening: RequestScreeningConfig::new_install(),
            thinking_policy: Default::default(),
            thinking_trigger_mode: None,
            prompt_cache_target_read_ratio: default_prompt_cache_target_read_ratio(),
            prompt_cache_token_scale: default_prompt_cache_token_scale(),
            prompt_cache_max_simulated_input_tokens:
                default_prompt_cache_max_simulated_input_tokens(),
            prompt_cache_cap_jitter_min_tokens: default_prompt_cache_cap_jitter_min_tokens(),
            prompt_cache_cap_jitter_max_tokens: default_prompt_cache_cap_jitter_max_tokens(),
            prompt_cache_scale_min_input_tokens: default_prompt_cache_scale_min_input_tokens(),
            prompt_cache_creation_control: PromptCacheCreationControlConfig::default(),
            prompt_cache_max_entries_per_account: default_prompt_cache_max_entries_per_account(),
            prompt_cache_max_entries_global: default_prompt_cache_max_entries_global(),
            prompt_cache_entry_ttl_secs: default_prompt_cache_entry_ttl_secs(),
            prompt_cache_estimated_bytes_limit: default_prompt_cache_estimated_bytes_limit(),
            reported_usage: ReportedUsageConfig::default(),
            cache_policy: CachePolicyConfig::default(),
            defined_cache_routes: Vec::new(),
            active_route_scenario_id: None,
            usage_record_limit: default_usage_record_limit(),
            tool_format_debug: ToolFormatDebugConfig::default(),
            request_capture: RequestCaptureConfig::default(),
            high_cache_threshold: default_high_cache_threshold(),
            default_endpoint: default_endpoint(),
            cli_protocol_version: default_cli_protocol_version(),
            ide_protocol_version: default_ide_protocol_version(),
            kiro_endpoint_fallback_enabled: false,
            kiro_endpoint_fallback_order: default_kiro_endpoint_fallback_order(),
            kiro_cli_feature_config_probing_enabled: false,
            same_account_endpoint_rotation_enabled: false,
            upstream_request_pacing_enabled: false,
            upstream_request_pacing_interval_micros:
                default_upstream_request_pacing_interval_micros(),
            upstream_request_pacing_max_delay_micros:
                default_upstream_request_pacing_max_delay_micros(),
            expose_proxy_warnings: default_expose_proxy_warnings(),
            audit_log_retention_enabled: false,
            audit_log_retention_days: default_audit_log_retention_days(),
            public_pool_view_enabled: false,
            public_pool_free_accounts: PublicPoolFreeAccounts::default(),
            external_pools: ExternalPoolsConfig::default(),
            fleet_risk_breaker: FleetRiskBreakerConfig::default(),
            slots: SlotsConfig::default(),
            runtime_config_db_version: None,
            screening_change_id: None,
            config_path: None,
        }
    }
}

impl Config {
    /// 获取默认配置文件路径
    pub fn default_config_path() -> &'static str {
        "config.json"
    }

    /// 获取有效的 Auth Region（用于 Token 刷新）
    /// 优先使用 auth_region，未配置时回退到 region
    pub fn effective_auth_region(&self) -> &str {
        self.auth_region.as_deref().unwrap_or(&self.region)
    }

    /// 获取有效的 API Region（用于 API 请求）
    /// 优先使用 api_region，未配置时回退到 region
    pub fn effective_api_region(&self) -> &str {
        self.api_region.as_deref().unwrap_or(&self.region)
    }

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
            cache_point: CachePointPolicy {
                enabled: self.kiro_cache_point_enabled,
                tools_only: self.kiro_cache_point_tools_only,
                record_plan: self.kiro_cache_point_record_plan,
            },
            bounds: CacheBoundsPolicy {
                max_entries_per_account: self.prompt_cache_max_entries_per_account,
                max_entries_global: self.prompt_cache_max_entries_global,
                entry_ttl_secs: self.prompt_cache_entry_ttl_secs,
                estimated_bytes_limit: self.prompt_cache_estimated_bytes_limit,
            },
            kiro_rs_tool: KiroRsToolCachePolicy::default(),
            stable_segment: StableSegmentCachePolicy::default(),
            hit_shaping: CacheHitShapingPolicy::default(),
            cold_request_guard: ColdRequestGuardPolicy::default(),
            kiro_rs_tool_plus: KiroRsToolPlusCachePolicy::default(),
            cache_ttl: CacheTtlPolicy::default(),
            zero_usage_repair: ZeroUsageRepairPolicy::default(),
        }
        .normalized()
    }

    #[cfg(test)]
    pub fn cache_policy_for_path(&self, path: &str) -> ResolvedCacheRoutePolicy {
        resolve_cache_policy_for_path(
            self.legacy_cache_route_policy_default(),
            &self.reported_usage,
            &self
                .cache_policy
                .clone()
                .with_builtin_path_defaults()
                .with_legacy_defined_cache_route_defaults(&self.defined_cache_routes),
            path,
        )
    }

    /// 返回规范化后的客户端调用 API Key 列表。
    ///
    /// 历史配置只包含 `apiKey`；新配置可以额外包含 `apiKeys`。这里统一去空、trim、去重，
    /// 并保留原始顺序，保证旧主 key 仍排在第一位。
    pub fn request_api_keys(&self) -> Vec<String> {
        let mut keys = normalize_request_api_keys(
            self.api_key
                .iter()
                .chain(self.api_keys.iter())
                .map(String::as_str),
        );
        for policy in &self.request_api_key_policies {
            keys.extend(normalize_request_api_keys([policy.api_key.as_str()]));
        }
        normalize_request_api_keys(keys)
    }

    /// Returns normalized managed policies with duplicate secrets collapsed.
    ///
    /// The first entry wins so an operator cannot accidentally change a
    /// client's limits by adding a duplicate later in the file.
    pub fn request_api_key_policies(&self) -> Vec<RequestApiKeyPolicy> {
        let mut seen = BTreeSet::new();
        self.request_api_key_policies
            .iter()
            .filter_map(|policy| policy.clone().normalized())
            .filter(|policy| seen.insert(policy.api_key.clone()))
            .collect()
    }

    pub fn set_request_api_key_policies(
        &mut self,
        policies: impl IntoIterator<Item = RequestApiKeyPolicy>,
    ) {
        let mut seen = BTreeSet::new();
        self.request_api_key_policies = policies
            .into_iter()
            .filter_map(RequestApiKeyPolicy::normalized)
            .filter(|policy| seen.insert(policy.api_key.clone()))
            .collect();
    }

    /// Validate that observability Redis cannot share the scheduler Redis fault domain.
    ///
    /// Redis logical databases and key prefixes still execute on the same single-threaded
    /// server. Treating `redis.url` and `observabilityRedis.url` as different merely because
    /// their paths or prefixes differ would therefore preserve the scheduler/usage race this
    /// setting is intended to prevent.
    pub fn validate_redis_fault_domains(&self) -> Result<(), String> {
        let Some(observability_url) = self.observability_redis.configured_url() else {
            return Ok(());
        };
        let Some(business_url) = self.redis.configured_url() else {
            return Err(
                "observabilityRedis.url requires redis.url so the two Redis fault domains can be validated"
                    .to_string(),
            );
        };
        let business = redis_authority_key(business_url)?;
        let observability = redis_authority_key(observability_url)?;
        if business == observability {
            return Err(
                "redis.url and observabilityRedis.url must use distinct Redis authorities; changing DB or keyPrefix is not sufficient"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// 按兼容格式写回客户端调用 API Key。
    ///
    /// 第一个 key 写入历史字段 `apiKey`，其余写入 `apiKeys`，这样旧版本/旧脚本仍能读取主 key。
    pub fn set_request_api_keys(&mut self, keys: impl IntoIterator<Item = impl AsRef<str>>) {
        let mut keys =
            normalize_request_api_keys(keys.into_iter().map(|key| key.as_ref().to_string()));
        self.api_key = keys.first().cloned();
        if !keys.is_empty() {
            keys.remove(0);
        }
        self.api_keys = keys;
    }

    /// 如果数据库 runtime config 缺少客户端调用 Key，则从文件配置补齐一次。
    pub fn fill_missing_access_keys_from(&mut self, file_config: &Config) -> bool {
        let mut changed = false;
        let missing_request_keys = self.request_api_keys().is_empty();
        if missing_request_keys {
            let file_keys = file_config.request_api_keys();
            if !file_keys.is_empty() {
                self.set_request_api_keys(file_keys);
                changed = true;
            }
        }
        if missing_request_keys
            && self.request_api_key_policies.is_empty()
            && !file_config.request_api_key_policies.is_empty()
        {
            self.set_request_api_key_policies(file_config.request_api_key_policies.clone());
            changed = true;
        }
        if self
            .admin_api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .is_none()
        {
            if let Some(admin_key) = file_config
                .admin_api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
            {
                self.admin_api_key = Some(admin_key.to_string());
                changed = true;
            }
        }
        changed
    }

    /// Apply one-way runtime config migrations that keep old PgSQL configs aligned
    /// with current built-in route semantics.
    pub fn apply_runtime_config_migrations(&mut self) -> bool {
        let migrated_empty_response = self.empty_response_policy.needs_legacy_migration;
        if migrated_empty_response {
            self.empty_response_policy = self.effective_empty_response_policy();
        }

        // 旧的提示词字段要按迁移前的版本号先做 v2–v12 的文本替换，所以在版本号推进前转换。
        let mut changed = migrated_empty_response | self.migrate_legacy_prompt_fields();
        changed |= self.cache_policy.migrate_builtin_no_cache_routes();
        if self.runtime_config_migration_version < 1 {
            if self.payload_guard_mode == PayloadGuardMode::Preemptive {
                self.payload_guard_mode = PayloadGuardMode::OnTooLong;
            }
            self.runtime_config_migration_version = 1;
            changed = true;
        }
        if self.runtime_config_migration_version < 2 {
            // 提示词文本替换已并入 migrate_legacy_prompt_fields。
            self.runtime_config_migration_version = 2;
            changed = true;
        }
        if self.runtime_config_migration_version < 3 {
            // 提示词文本替换已并入 migrate_legacy_prompt_fields。
            self.runtime_config_migration_version = 3;
            changed = true;
        }
        if self.runtime_config_migration_version < 4 {
            // 提示词文本替换已并入 migrate_legacy_prompt_fields。
            self.runtime_config_migration_version = 4;
            changed = true;
        }
        if self.runtime_config_migration_version < 5 {
            // v0.0.108 split Redis coordinator failures out of the existing
            // capacity fallback switch and materialized the new flag as false.
            // Preserve the broad fallback intent of old external-pool configs
            // once; an operator can explicitly disable it again after v5.
            if self.external_pools.external_pools_enabled
                && self.external_pools.fallback_on_local_capacity_exhausted
                && self.external_pools.fallback_on_no_available_credentials
                && self.external_pools.fallback_on_local_transient_exhausted
                && !self.external_pools.fallback_on_scheduler_redis_degraded
            {
                self.external_pools.fallback_on_scheduler_redis_degraded = true;
            }
            // An unbounded external capacity wait can amplify a local Redis
            // outage into permanently queued requests. Zero now migrates to
            // the documented safe default; runtime also applies this bound.
            if self.external_pools.external_pool_capacity_mode == ExternalPoolCapacityMode::Wait
                && self.external_pools.external_pool_dispatch_max_wait_secs == 0
            {
                self.external_pools.external_pool_dispatch_max_wait_secs =
                    default_external_pool_dispatch_max_wait_secs();
            }
            self.runtime_config_migration_version = 5;
            changed = true;
        }
        if self.runtime_config_migration_version < 6 {
            // 提示词文本替换已并入 migrate_legacy_prompt_fields。
            self.runtime_config_migration_version = 6;
            changed = true;
        }
        if self.runtime_config_migration_version < 7 {
            // Historical rollup compression is an offline maintenance operation. A live
            // instance can block usage writers long enough for their bounded retries to drop
            // records, so an old persisted startup toggle must not reactivate that path.
            self.postgres.compress_usage_rollups_on_start = false;
            self.runtime_config_migration_version = 7;
            changed = true;
        }
        if self.runtime_config_migration_version < 8 {
            // v8 used to switch the local pool circuit on. It is off by default now: a
            // risk-controlled account disables only itself and the rest of the pool keeps
            // serving. The persisted value is left as it is.
            self.runtime_config_migration_version = 8;
            changed = true;
        }
        if self.runtime_config_migration_version < 9 {
            // 提示词相关的改动已并入 migrate_legacy_prompt_fields。
            self.runtime_config_migration_version = 9;
            changed = true;
        }
        if self.runtime_config_migration_version < 10 {
            // Model-mismatch 404s are routed through the same cross-pool retry path as the
            // existing model-unavailable errors. Historical runtime configs may still be missing
            // the exact 404 code even though the code path now classifies it as retryable.
            if !self
                .external_pools
                .external_pool_retry_status_codes
                .contains(&404)
            {
                self.external_pools
                    .external_pool_retry_status_codes
                    .insert(0, 404);
            }
            self.runtime_config_migration_version = 10;
            changed = true;
        }
        if self.runtime_config_migration_version < 11 {
            // 提示词相关的改动已并入 migrate_legacy_prompt_fields。
            self.runtime_config_migration_version = 11;
            changed = true;
        }
        if self.runtime_config_migration_version < 12 {
            // 提示词相关的改动已并入 migrate_legacy_prompt_fields。
            self.runtime_config_migration_version = 12;
            changed = true;
        }
        if self.runtime_config_migration_version < 13 {
            // v13：提示词配置改为 promptInjection / routeFeatures（见 migrate_legacy_prompt_fields）。
            self.runtime_config_migration_version = 13;
            changed = true;
        }
        if self.runtime_config_migration_version < 14 {
            // v14：任务质量和分块写入策略换了内置文本。保存下来的文本若等于旧内置文本，
            // 说明运营者没改过，删掉后使用新内置文本；改过的文本保持不变。
            self.prompt_injection.drop_previous_default_texts();
            self.runtime_config_migration_version = 14;
            changed = true;
        }
        if self.runtime_config_migration_version < 15 {
            self.kiro_version_legacy_auto_sync_migration = self.kiro_version_auto_sync_enabled;
            self.runtime_config_migration_version = 15;
            changed = true;
        }
        if self.runtime_config_migration_version < 16 {
            // v16：`no_cache` 变成真正的无缓存（请求剥掉 cache_control、响应 cache usage 归零），
            // 原来的「不整形、原样透传」抽成 `passthrough`。旧路由上的 no_cache 迁到 passthrough，
            // 行为保持不变。
            self.cache_policy.migrate_no_cache_to_passthrough();
            self.runtime_config_migration_version = 16;
            changed = true;
        }
        changed
    }

    /// 旧字段（`promptSteering`、`thinkingTriggerMode`、`bodyConversion` 里的两个提示词开关和
    /// `modelDrivenWebSearch`）存在时，转换成等价的 `promptInjection` / `routeFeatures` /
    /// `claudeModelsOnly`，然后清掉旧字段。返回是否有改动。
    ///
    /// 只看旧字段是否存在、不看版本号：配置文件加载时版本号会直接设成最新，旧实例写回 PgSQL
    /// 的配置也可能带着最新版本号，两种情况都要转换。旧字段无法解析时保留新字段的现值并记录错误。
    pub fn migrate_legacy_prompt_fields(&mut self) -> bool {
        use super::prompt_injection::{legacy, migrate};
        let raw_steering = self.prompt_steering.take();
        let thinking_trigger_mode = self.thinking_trigger_mode.take();
        let chunked_tool_policy = self.body_conversion.chunked_tool_policy.take();
        let thinking_prompt_controls = self.body_conversion.thinking_prompt_controls.take();
        let model_driven_web_search = self.body_conversion.model_driven_web_search.take();
        let prompt_steering = match raw_steering {
            Some(value) => match serde_json::from_value::<legacy::PromptSteeringConfig>(value) {
                Ok(mut steering) => {
                    legacy::apply_legacy_versioned_migrations(
                        &mut steering,
                        self.runtime_config_migration_version,
                    );
                    Some(steering)
                }
                Err(error) => {
                    tracing::error!(%error, "旧 promptSteering 配置无法解析，提示词注入保持当前配置");
                    return true;
                }
            },
            None => None,
        };
        let legacy_fields = migrate::LegacyPromptFields {
            prompt_steering,
            thinking_trigger_mode,
            chunked_tool_policy,
            thinking_prompt_controls,
            model_driven_web_search,
        };
        if legacy_fields.is_empty() {
            return false;
        }
        let migrated = migrate::migrate(legacy_fields, self.compat_profile);
        self.prompt_injection = migrated.prompt_injection;
        self.route_features = migrated.route_features;
        self.claude_models_only = migrated.claude_models_only;
        tracing::info!("旧提示词配置已转换为 promptInjection / routeFeatures");
        true
    }

    pub fn effective_empty_response_policy(
        &self,
    ) -> crate::model::empty_response::EmptyResponsePolicy {
        if self.empty_response_policy.needs_legacy_migration {
            let mut policy = crate::model::empty_response::EmptyResponsePolicy::from_legacy(
                self.kiro_upstream_stream_retry_enabled,
                self.kiro_upstream_stream_retry_max_attempts,
                self.kiro_upstream_usage_only_retry_max_attempts,
                self.kiro_upstream_stream_retry_on_idle_timeout,
                self.kiro_upstream_stream_retry_on_read_error,
                self.kiro_upstream_stream_retry_on_status_error,
            );
            policy
                .scenarios
                .extend(self.empty_response_policy.scenarios.clone());
            policy
        } else {
            let mut policy = crate::model::empty_response::EmptyResponsePolicy::default();
            policy.enabled = self.empty_response_policy.enabled;
            policy
                .scenarios
                .extend(self.empty_response_policy.scenarios.clone());
            policy
        }
    }

    /// 从文件加载配置
    pub fn load<P: AsRef<Path>>(path: P) -> anyhow::Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            // 配置文件不存在时仍应用部署环境变量；否则纯环境部署无法启用独立存储故障域。
            let mut config = Self::default();
            config.apply_env_overrides();
            config
                .validate_redis_fault_domains()
                .map_err(anyhow::Error::msg)?;
            config.config_path = Some(path.to_path_buf());
            return Ok(config);
        }

        let content = fs::read_to_string(path)?;
        let mut config: Config = serde_json::from_str(&content)?;
        config.runtime_config_migration_version = CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION;
        config.migrate_legacy_prompt_fields();
        config.apply_attribution_clean();
        config.apply_env_overrides();
        config
            .validate_redis_fault_domains()
            .map_err(anyhow::Error::msg)?;
        config
            .thinking_policy
            .validate()
            .map_err(anyhow::Error::msg)?;
        config.empty_response_policy = config.effective_empty_response_policy();
        config
            .empty_response_policy
            .validate()
            .map_err(anyhow::Error::msg)?;
        config.config_path = Some(path.to_path_buf());
        Ok(config)
    }

    /// 应用归因纯净档（见 [`Config::attribution_clean`]）。
    ///
    /// 只关代理自己加的东西：注入项、路由触发、模型降级、payload 裁剪与转换改写。
    /// 协议必需的 system 折叠、信封与签名合成保持不动，否则请求根本发不出去。
    fn apply_attribution_clean(&mut self) {
        if !self.attribution_clean {
            return;
        }
        self.payload_guard_enabled = false;
        self.model_mapping.allow_version_fallback = false;
        self.model_mapping.allow_cross_family_fallback = false;
        self.model_mapping.rules.clear();
        self.prompt_injection.apply_to_count_tokens = false;
        for setting in self.prompt_injection.defaults.values_mut() {
            setting.enabled = false;
            if setting.external_pool.is_some() {
                setting.external_pool = Some(false);
            }
        }
        self.prompt_injection.path_overrides.clear();
        self.route_features.defaults.thinking_model_name = false;
        self.route_features.defaults.thinking_trigger = ThinkingTriggerMode::Off;
        self.route_features.defaults.channel_leak_guard = false;
        self.route_features.defaults.channel_leak_guard_stream = false;
        self.route_features.defaults.model_driven_web_search = false;
        self.route_features.path_overrides.clear();
        self.payload_shaping.enabled = false;
        self.body_conversion.tool_schema_normalization = false;
        self.body_conversion.tool_name_mapping = false;
        self.body_conversion.tool_choice_steering = false;
        self.body_conversion.tool_pairing_repair = false;
        self.body_conversion.history_placeholder_tools = false;
        self.body_conversion.system_fold = SystemFoldMode::Inline;
    }

    /// Reapply process-owned storage endpoints after loading the persisted runtime config.
    ///
    /// Runtime configuration lives in PostgreSQL, while deployment URLs remain process
    /// authority. Applying these overrides again prevents a stale persisted URL from selecting
    /// the wrong observability fault domain on restart.
    pub(crate) fn apply_storage_env_overrides(&mut self) {
        self.apply_env_overrides();
    }

    fn apply_env_overrides(&mut self) {
        if let Ok(url) = std::env::var("KIRO_RS_POSTGRES_URL") {
            if !url.trim().is_empty() {
                self.postgres.url = Some(url);
            }
        }
        if let Some(parsed) = std::env::var("KIRO_RS_POSTGRES_MAX_CONNECTIONS")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
        {
            self.postgres.max_connections = parsed.max(1);
        }
        if let Some(parsed) = std::env::var("KIRO_RS_POSTGRES_USAGE_MAX_CONNECTIONS")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
        {
            self.postgres.usage_max_connections = parsed.max(1);
        }
        if let Ok(value) = std::env::var("KIRO_RS_POSTGRES_MIGRATE_ON_START") {
            if let Some(parsed) = parse_env_bool(&value) {
                self.postgres.migrate_on_start = parsed;
            }
        }
        if let Ok(value) = std::env::var("KIRO_RS_POSTGRES_COMPRESS_USAGE_ROLLUPS_ON_START") {
            if let Some(parsed) = parse_env_bool(&value) {
                self.postgres.compress_usage_rollups_on_start = parsed;
            }
        }
        if let Ok(url) = std::env::var("KIRO_RS_REDIS_URL") {
            if !url.trim().is_empty() {
                self.redis.url = Some(url);
            }
        }
        if let Ok(url) = std::env::var("KIRO_RS_OBSERVABILITY_REDIS_URL") {
            if !url.trim().is_empty() {
                self.observability_redis.url = Some(url);
            }
        }
        if let Ok(prefix) = std::env::var("KIRO_RS_OBSERVABILITY_REDIS_KEY_PREFIX") {
            if !prefix.trim().is_empty() {
                self.observability_redis.key_prefix = prefix;
            }
        }
    }

    /// 设置运行时配置路径元数据。数据库加载的配置没有对应文件路径。
    pub(crate) fn set_config_path_for_runtime(&mut self, path: Option<PathBuf>) {
        self.config_path = path;
    }
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ===== vm 一期 P1-4/P1-5/P1-8 开关默认值与 camelCase 往返 =====

    #[test]
    fn vm_p1_switches_default_to_disabled_and_keep_current_behavior() {
        let config = Config::default();
        assert!(!config.token_refresh_background_jitter_enabled);
        assert_eq!(
            config.token_refresh_background_jitter_max_secs,
            DEFAULT_TOKEN_REFRESH_BACKGROUND_JITTER_MAX_SECS
        );
        assert!(!config.scheduling_jitter.enabled);
        assert_eq!(config.scheduling_jitter.factor, 0.1);
        assert!(
            config.scheduling_jitter.band().is_none(),
            "默认关闭时抖动带必须解析为 None"
        );
        assert!(!config.fleet_risk_breaker.enabled);
        assert_eq!(config.fleet_risk_breaker.window_secs, 3_600);
        assert_eq!(config.fleet_risk_breaker.min_incidents, 5);
        assert_eq!(config.fleet_risk_breaker.account_divisor, 10);
    }

    #[test]
    fn vm_p1_switches_round_trip_with_camel_case_keys() {
        let config = Config::default();
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(
            json["tokenRefreshBackgroundJitterEnabled"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(
            json["tokenRefreshBackgroundJitterMaxSecs"],
            serde_json::json!(DEFAULT_TOKEN_REFRESH_BACKGROUND_JITTER_MAX_SECS)
        );
        assert_eq!(
            json["schedulingJitter"]["enabled"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(json["schedulingJitter"]["factor"], serde_json::json!(0.1));
        assert_eq!(
            json["fleetRiskBreaker"]["enabled"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(
            json["fleetRiskBreaker"]["windowSecs"],
            serde_json::json!(3_600)
        );
        assert_eq!(
            json["fleetRiskBreaker"]["minIncidents"],
            serde_json::json!(5)
        );
        assert_eq!(
            json["fleetRiskBreaker"]["accountDivisor"],
            serde_json::json!(10)
        );

        let parsed: Config = serde_json::from_value(json).unwrap();
        assert!(!parsed.token_refresh_background_jitter_enabled);
        assert!(!parsed.scheduling_jitter.enabled);
        assert!(!parsed.fleet_risk_breaker.enabled);
    }

    #[test]
    fn vm_p1_switches_parse_explicit_overrides_and_partial_nested_objects() {
        let mut json = serde_json::to_value(Config::default()).unwrap();
        json["tokenRefreshBackgroundJitterEnabled"] = serde_json::json!(true);
        json["tokenRefreshBackgroundJitterMaxSecs"] = serde_json::json!(300);
        json["schedulingJitter"] = serde_json::json!({"enabled": true, "factor": 0.25});
        json["fleetRiskBreaker"] = serde_json::json!({
            "enabled": true,
            "windowSecs": 1800,
            "minIncidents": 7,
            "accountDivisor": 8,
        });
        let parsed: Config = serde_json::from_value(json).unwrap();
        assert!(parsed.token_refresh_background_jitter_enabled);
        assert_eq!(parsed.token_refresh_background_jitter_max_secs, 300);
        assert!(parsed.scheduling_jitter.enabled);
        assert_eq!(parsed.scheduling_jitter.factor, 0.25);
        assert!(parsed.scheduling_jitter.band().is_some());
        assert!(parsed.fleet_risk_breaker.enabled);
        assert_eq!(parsed.fleet_risk_breaker.window_secs, 1800);
        assert_eq!(parsed.fleet_risk_breaker.threshold_for(80), 10);

        // 嵌套对象缺省字段时回落到各自默认值。
        let jitter: SchedulingJitterConfig =
            serde_json::from_value(serde_json::json!({"enabled": true})).unwrap();
        assert_eq!(jitter.factor, 0.1);
        let breaker: FleetRiskBreakerConfig =
            serde_json::from_value(serde_json::json!({"enabled": true})).unwrap();
        assert_eq!(breaker.window_secs, 3_600);
        assert_eq!(breaker.min_incidents, 5);
        assert_eq!(breaker.account_divisor, 10);
    }

    #[test]
    fn attribution_clean_turns_off_proxy_injections_and_model_downgrade() {
        let mut config = Config::default();
        config.attribution_clean = true;
        config.model_mapping.allow_version_fallback = true;
        config.route_features.defaults.thinking_trigger = ThinkingTriggerMode::RealRequest;
        config
            .prompt_injection
            .path_overrides
            .entry("/cc".to_string())
            .or_default()
            .entry(InjectionId::TaskQuality)
            .or_default()
            .enabled = Some(true);
        config.payload_guard_enabled = true;

        config.apply_attribution_clean();

        assert!(!config.model_mapping.allow_version_fallback);
        assert!(!config.model_mapping.allow_cross_family_fallback);
        assert_eq!(
            config.route_features.defaults.thinking_trigger,
            ThinkingTriggerMode::Off
        );
        assert!(config.prompt_injection.path_overrides.is_empty());
        assert!(
            config
                .prompt_injection
                .defaults
                .values()
                .all(|setting| !setting.enabled),
            "every injection item must be disabled"
        );
        assert!(!config.payload_guard_enabled);
    }

    #[test]
    fn attribution_clean_leaves_config_untouched_when_disabled() {
        let mut config = Config::default();
        let before = serde_json::to_value(&config).expect("serialize config");
        config.apply_attribution_clean();
        let after = serde_json::to_value(&config).expect("serialize config");
        assert_eq!(before, after);
    }

    #[test]
    fn request_version_snapshot_is_not_serialized_into_runtime_config() {
        let mut config = Config::default();
        config.kiro_version = "0.11.107".to_string();
        config.pin_kiro_version_for_request("1.4.121".to_string());

        assert_eq!(config.effective_kiro_version(), "1.4.121");
        let serialized = serde_json::to_value(&config).expect("serialize config");
        assert!(serialized.get("kiroVersionRequestSnapshot").is_none());
    }

    /// P1：特性旗标探测开关默认关闭，且按 camelCase 序列化。
    #[test]
    fn cli_feature_config_probing_defaults_off_and_serializes_camel_case() {
        let config = Config::default();
        assert!(!config.kiro_cli_feature_config_probing_enabled);

        let serialized = serde_json::to_value(&config).expect("serialize config");
        assert_eq!(
            serialized.get("kiroCliFeatureConfigProbingEnabled"),
            Some(&serde_json::Value::Bool(false))
        );

        let parsed: Config = serde_json::from_value(serde_json::json!({
            "kiroCliFeatureConfigProbingEnabled": true
        }))
        .expect("config without other fields");
        assert!(parsed.kiro_cli_feature_config_probing_enabled);
    }

    /// P1-3/P1-6：实验开关默认关闭、参数带默认值，且按 camelCase 序列化。
    #[test]
    fn endpoint_rotation_and_request_pacing_default_off_and_serialize_camel_case() {
        let config = Config::default();
        assert!(!config.same_account_endpoint_rotation_enabled);
        assert!(!config.upstream_request_pacing_enabled);
        assert_eq!(
            config.upstream_request_pacing_interval_micros,
            crate::kiro::pacing::DEFAULT_UPSTREAM_REQUEST_PACING_INTERVAL_MICROS
        );
        assert_eq!(
            config.upstream_request_pacing_max_delay_micros,
            crate::kiro::pacing::DEFAULT_UPSTREAM_REQUEST_PACING_MAX_DELAY_MICROS
        );

        let serialized = serde_json::to_value(&config).expect("serialize config");
        assert_eq!(
            serialized.get("sameAccountEndpointRotationEnabled"),
            Some(&serde_json::Value::Bool(false))
        );
        assert_eq!(
            serialized.get("upstreamRequestPacingEnabled"),
            Some(&serde_json::Value::Bool(false))
        );
        assert_eq!(
            serialized.get("upstreamRequestPacingIntervalMicros"),
            Some(&serde_json::json!(
                crate::kiro::pacing::DEFAULT_UPSTREAM_REQUEST_PACING_INTERVAL_MICROS
            ))
        );

        let parsed: Config = serde_json::from_value(serde_json::json!({
            "sameAccountEndpointRotationEnabled": true,
            "upstreamRequestPacingEnabled": true,
            "upstreamRequestPacingIntervalMicros": 250,
            "upstreamRequestPacingMaxDelayMicros": 5000
        }))
        .expect("config without other fields");
        assert!(parsed.same_account_endpoint_rotation_enabled);
        assert!(parsed.upstream_request_pacing_enabled);
        assert_eq!(parsed.upstream_request_pacing_interval_micros, 250);
        assert_eq!(parsed.upstream_request_pacing_max_delay_micros, 5000);
    }

    #[test]
    fn code_execution_defaults_to_disabled_and_supports_longest_route_override() {
        let parsed: super::BodyConversionConfig =
            serde_json::from_value(serde_json::json!({})).expect("body conversion");
        assert!(!parsed.code_execution.enabled);
        assert_eq!(parsed.code_execution.timeout_ms, 5_000);
        let mut config = super::CodeExecutionConfig::default();
        config.path_overrides.insert("/dfcache".to_string(), true);
        config
            .path_overrides
            .insert("/dfcache/mine-hak".to_string(), false);
        assert!(config.enabled_for_route("/dfcache/other/v1/messages"));
        assert!(!config.enabled_for_route("/dfcache/mine-hak/v1/messages"));
        assert!(!config.enabled_for_route("/dfcachex/v1/messages"));
    }

    #[test]
    fn observability_redis_is_optional_and_uses_its_own_prefix() {
        let config: Config = serde_json::from_str("{}").unwrap();
        assert!(config.observability_redis.url.is_none());
        assert_eq!(
            config.observability_redis.key_prefix,
            "kiro_rs:observability"
        );
        assert!(config.validate_redis_fault_domains().is_ok());
    }

    #[test]
    fn observability_redis_rejects_the_business_authority_even_with_another_db_or_prefix() {
        for observability_url in [
            "redis://cache.internal:6379/0",
            "redis://cache.internal:6379/15",
            "rediss://CACHE.INTERNAL:6379/7",
        ] {
            let mut config = Config::default();
            config.redis.url = Some("redis://cache.internal:6379/0".to_string());
            config.redis.key_prefix = "business".to_string();
            config.observability_redis.url = Some(observability_url.to_string());
            config.observability_redis.key_prefix = "observability".to_string();

            let error = config.validate_redis_fault_domains().unwrap_err();
            assert!(error.contains("distinct Redis authorities"), "{error}");
        }

        for observability_url in ["redis://localhost:6379/15", "redis://[::1]:6379/15"] {
            let mut config = Config::default();
            config.redis.url = Some("redis://127.0.0.1:6379/0".to_string());
            config.observability_redis.url = Some(observability_url.to_string());
            assert!(
                config
                    .validate_redis_fault_domains()
                    .unwrap_err()
                    .contains("distinct Redis authorities")
            );
        }
    }

    #[test]
    fn observability_redis_accepts_a_distinct_network_authority() {
        for observability_url in [
            "redis://cache.internal:6380/0",
            "redis://metrics.internal:6379/0",
        ] {
            let mut config = Config::default();
            config.redis.url = Some("redis://cache.internal:6379/0".to_string());
            config.observability_redis.url = Some(observability_url.to_string());
            assert!(
                config.validate_redis_fault_domains().is_ok(),
                "{observability_url} should be a distinct authority"
            );
        }
    }

    #[test]
    fn observability_redis_requires_a_valid_business_authority() {
        let mut missing_business = Config::default();
        missing_business.observability_redis.url =
            Some("redis://metrics.internal:6379/0".to_string());
        assert!(
            missing_business
                .validate_redis_fault_domains()
                .unwrap_err()
                .contains("requires redis.url")
        );

        let mut invalid_observability = Config::default();
        invalid_observability.redis.url = Some("redis://cache.internal:6379/0".to_string());
        invalid_observability.observability_redis.url = Some("not a URL".to_string());
        assert!(
            invalid_observability
                .validate_redis_fault_domains()
                .unwrap_err()
                .contains("absolute")
        );
    }

    #[test]
    fn default_compat_profile_is_claude_code() {
        assert_eq!(Config::default().compat_profile, CompatProfile::ClaudeCode);
    }

    #[test]
    fn default_kiro_agent_mode_strategy_preserves_vibe() {
        assert_eq!(
            Config::default().kiro_agent_mode_strategy,
            KiroAgentModeStrategy::Vibe
        );
    }

    #[test]
    fn cache_hit_shaping_round_trips_and_resolves_per_strategy() {
        let json = r#"{
            "pathOverrides": {
                "/dfcache/minea": {
                    "cacheType": "current_high_cache",
                    "hitShaping": { "targetHitRatio": 0.85, "minCacheCreationTokens": 2048 }
                },
                "/dfcache/kiro": { "cacheType": "kiro_rs_tool" },
                "/na": { "cacheType": "no_cache" }
            }
        }"#;
        let cache_policy: CachePolicyConfig = serde_json::from_str(json).unwrap();
        let round_trip: CachePolicyConfig =
            serde_json::from_str(&serde_json::to_string(&cache_policy).unwrap()).unwrap();
        assert_eq!(round_trip, cache_policy);

        let config = Config {
            cache_policy,
            ..Config::default()
        };
        let minea = config
            .cache_policy_for_path("/dfcache/minea/v1/messages")
            .policy
            .hit_shaping;
        // 没有显式开启时保持关闭。
        assert!(!minea.enabled);
        assert_eq!(minea.target_hit_ratio, 0.85);
        assert_eq!(minea.min_cache_creation_tokens, 2048);
        assert_eq!(minea.min_cache_read_tokens, 1024);

        // 默认关闭，没有单独配置的策略继承默认值。
        assert!(!CacheHitShapingPolicy::default().enabled);
        let kiro = config
            .cache_policy_for_path("/dfcache/kiro/v1/messages")
            .policy
            .hit_shaping;
        assert_eq!(kiro, CacheHitShapingPolicy::default());
        let v1 = config
            .cache_policy_for_path("/v1/messages")
            .policy
            .hit_shaping;
        assert_eq!(v1, CacheHitShapingPolicy::default());

        // no_cache 不整形。
        let na = config
            .cache_policy_for_path("/na/v1/messages")
            .policy
            .hit_shaping;
        assert!(!na.enabled);
    }

    #[test]
    fn cold_request_guard_defaults_off_and_resolves_per_route() {
        let mut config = Config::default();
        assert!(
            !config
                .cache_policy_for_path("/dfcache/minea/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        let patch: CacheRoutePolicyPatch = serde_json::from_value(serde_json::json!({
            "cacheType": "current_high_cache",
            "coldRequestGuard": {"enabled": true}
        }))
        .expect("patch json");
        assert_eq!(
            patch.cold_request_guard,
            Some(ColdRequestGuardPolicyPatch {
                enabled: Some(true)
            })
        );
        assert!(!patch.is_empty());
        config
            .cache_policy
            .path_overrides
            .insert("/dfcache/minea".to_string(), patch.clone());
        assert!(
            config
                .cache_policy_for_path("/dfcache/minea/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        // 其他路由不受影响；no_cache 路由始终关闭。
        assert!(
            !config
                .cache_policy_for_path("/dfcache/mineb/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        config.cache_policy.path_overrides.insert(
            "/na".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::NoCache),
                ..patch
            },
        );
        assert!(
            !config
                .cache_policy_for_path("/na/v1/messages")
                .policy
                .cold_request_guard
                .enabled
        );
        // 序列化往返：未配置时不输出多余字段以外的变化。
        let empty = CacheRoutePolicyPatch::default();
        assert!(empty.is_empty());
        let round_trip: CacheRoutePolicyPatch = serde_json::from_value(
            serde_json::to_value(&config.cache_policy.path_overrides["/dfcache/minea"]).unwrap(),
        )
        .unwrap();
        assert_eq!(
            round_trip.cold_request_guard,
            Some(ColdRequestGuardPolicyPatch {
                enabled: Some(true)
            })
        );
    }

    #[test]
    fn zero_usage_repair_defaults_on_and_layers_template_and_route_overrides() {
        let mut config = Config::default();
        let defaults = config
            .cache_policy_for_path("/dfcache/minea/v1/messages")
            .policy
            .zero_usage_repair;
        assert!(defaults.input.enabled && defaults.output.enabled);
        assert_eq!(defaults.output.fallback, ZeroUsageFallback::Keep);
        assert_eq!(defaults.output.ratio_percent, 0.5);

        // 模板改输出兜底为按比例，路由再单独关掉输入估算。
        config.cache_policy.current_high_cache = serde_json::from_value(serde_json::json!({
            "zeroUsageRepair": {"output": {"fallback": "ratio", "ratioPercent": 1.5, "maxTokens": 80}}
        }))
        .expect("template patch");
        let route_patch: CacheRoutePolicyPatch = serde_json::from_value(serde_json::json!({
            "cacheType": "current_high_cache",
            "zeroUsageRepair": {"input": {"enabled": false}}
        }))
        .expect("route patch");
        assert!(!route_patch.is_empty());
        config
            .cache_policy
            .path_overrides
            .insert("/dfcache/minea".to_string(), route_patch.clone());
        let resolved = config
            .cache_policy_for_path("/dfcache/minea/v1/messages")
            .policy
            .zero_usage_repair;
        assert!(!resolved.input.enabled);
        assert!(resolved.output.enabled);
        assert_eq!(resolved.output.fallback, ZeroUsageFallback::Ratio);
        assert_eq!(resolved.output.ratio_percent, 1.5);
        assert_eq!(resolved.output.max_tokens, 80);

        // 无缓存路由同样生效（零用量修复与缓存策略无关）。
        config.cache_policy.path_overrides.insert(
            "/na".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::NoCache),
                ..route_patch.clone()
            },
        );
        let no_cache = config
            .cache_policy_for_path("/na/v1/messages")
            .policy
            .zero_usage_repair;
        assert!(!no_cache.input.enabled);
        assert!(no_cache.output.enabled);

        let round_trip: CacheRoutePolicyPatch =
            serde_json::from_value(serde_json::to_value(&route_patch).unwrap()).unwrap();
        assert_eq!(round_trip.zero_usage_repair, route_patch.zero_usage_repair);
    }

    #[test]
    fn zero_usage_repair_rejects_invalid_route_values() {
        let patch: CacheRoutePolicyPatch = serde_json::from_value(serde_json::json!({
            "cacheType": "no_cache",
            "zeroUsageRepair": {"output": {"fallback": "range", "minTokens": 30, "maxTokens": 10}}
        }))
        .expect("patch json");
        let base = Config::default()
            .cache_policy_for_path("/cc/v1/messages")
            .policy;
        let err = patch.validate("routes./cc.cachePolicy", base).unwrap_err();
        assert!(err.contains("zeroUsageRepair.output.maxTokens"), "{err}");
    }

    #[test]
    fn cache_hit_shaping_rejects_out_of_range_values() {
        let patch = CacheRoutePolicyPatch {
            hit_shaping: Some(CacheHitShapingPolicyPatch {
                target_hit_ratio: Some(1.2),
                ..CacheHitShapingPolicyPatch::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        let base = Config::default().legacy_cache_route_policy_default();
        assert!(patch.validate("test", base.clone()).is_err());
        let patch = CacheRoutePolicyPatch {
            hit_shaping: Some(CacheHitShapingPolicyPatch {
                min_cache_read_tokens: Some(-1),
                ..CacheHitShapingPolicyPatch::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        assert!(patch.validate("test", base).is_err());
    }

    #[test]
    fn default_prompt_cache_target_read_ratio_is_98_percent() {
        assert_eq!(Config::default().prompt_cache_target_read_ratio, 0.98);
    }

    #[test]
    fn weighted_capacity_defaults_disabled_and_costs_one_unit() {
        let config = Config::default();

        assert!(!config.weighted_capacity.enabled);
        assert_eq!(config.weighted_capacity.max_units_per_request, 8);
        assert_eq!(config.weighted_capacity.units_for_tokens(0), 1);
        assert_eq!(config.weighted_capacity.units_for_tokens(1_000_000), 1);
    }

    #[test]
    fn weighted_capacity_deserializes_missing_field_as_disabled() {
        let config: Config = serde_json::from_str("{}").unwrap();

        assert!(!config.weighted_capacity.enabled);
        assert_eq!(config.weighted_capacity.units_for_tokens(700_000), 1);
    }

    #[test]
    fn weighted_capacity_enabled_maps_token_tiers() {
        let config = WeightedCapacityConfig {
            enabled: true,
            max_units_per_request: 8,
            tiers: vec![
                WeightedCapacityTier {
                    min_tokens: 0,
                    units: 1,
                },
                WeightedCapacityTier {
                    min_tokens: 100_000,
                    units: 2,
                },
                WeightedCapacityTier {
                    min_tokens: 300_000,
                    units: 4,
                },
                WeightedCapacityTier {
                    min_tokens: 700_000,
                    units: 8,
                },
            ],
        };

        assert_eq!(config.units_for_tokens(99_999), 1);
        assert_eq!(config.units_for_tokens(100_000), 2);
        assert_eq!(config.units_for_tokens(450_000), 4);
        assert_eq!(config.units_for_tokens(1_000_000), 8);
    }

    #[test]
    fn default_runtime_controls_are_conservative() {
        let config = Config::default();

        assert_eq!(
            config.runtime_config_migration_version,
            CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        assert_eq!(config.postgres.max_connections, 10);
        assert_eq!(config.postgres.usage_max_connections, 4);
        assert!(config.postgres.migrate_on_start);
        assert!(!config.postgres.compress_usage_rollups_on_start);
        assert_eq!(config.redis.key_prefix, "kiro_rs:local");
        assert_eq!(config.credential_rpm, Some(100));
        assert_eq!(config.credential_max_concurrent_requests, 30);
        assert_eq!(config.credential_info_refresh_concurrency, 3);
        assert_eq!(config.credential_transient_cooldown_secs, 10);
        assert_eq!(config.credential_rate_limit_cooldown_secs, 30);
        assert_eq!(config.credential_server_error_cooldown_secs, 5);
        assert_eq!(config.credential_auth_error_cooldown_secs, 10);
        assert_eq!(config.credential_cooldown_backoff_multiplier, 2.0);
        assert_eq!(config.credential_probation_secs, 30);
        assert!(
            !config.credential_empty_turn_cooldown_enabled,
            "空回默认不让账号冷却"
        );
        assert!(
            !config.credential_upstream_failure_cooldown_enabled,
            "上游故障默认不让账号冷却"
        );
        assert_eq!(config.credential_auto_heal_min_interval_secs, 300);
        assert_eq!(config.credential_auto_heal_max_consecutive_rounds, 5);
        assert!(
            !config.kiro_version_auto_sync_enabled,
            "版本号自动同步默认关闭"
        );
        assert!(
            !config.kiro_runtime_domain_enabled,
            "新版 Kiro 域名默认关闭"
        );
        assert_eq!(config.credential_max_cooldown_secs, 300);
        assert_eq!(config.credential_dispatch_max_wait_secs, 5);
        assert_eq!(config.kiro_upstream_response_timeout_secs, 180);
        assert_eq!(config.kiro_upstream_stream_idle_timeout_secs, 180);
        assert_eq!(config.kiro_upstream_stream_max_duration_secs, 3600);
        assert_eq!(config.stream_keepalive_interval_secs, 5);
        assert_eq!(config.stream_pre_output_hold_secs, 15);
        assert_eq!(config.stream_first_output_timeout_secs, 0);
        assert!(config.kiro_upstream_stream_retry_enabled);
        assert_eq!(config.kiro_upstream_stream_retry_max_attempts, 6);
        assert_eq!(config.kiro_upstream_usage_only_retry_max_attempts, 2);
        assert!(config.kiro_upstream_stream_retry_on_idle_timeout);
        assert!(config.kiro_upstream_stream_retry_on_read_error);
        assert!(config.kiro_upstream_stream_retry_on_status_error);
        assert_eq!(config.kiro_upstream_base_url, None);
        assert_eq!(config.credential_retry_max_attempts, 0);
        // 狂暴模式必须默认关闭：开启会显著放大上游请求量，必须由用户显式打开。
        assert!(
            !config.local_berserk_mode_enabled,
            "狂暴模式必须默认关闭，否则会在未经用户确认的情况下放大上游限流"
        );
        assert!(
            !config.kiro_upstream_region_rotation_enabled,
            "端点轮换总开关必须默认关闭，保证默认使用改造之前的端点"
        );
        assert!(!config.kiro_region_profile_arn_mismatch_allowed);
        assert_eq!(config.local_berserk_max_rounds, 1);
        assert_eq!(config.local_berserk_round_delay_ms, 1_000);
        assert_eq!(config.credential_in_flight_lease_max_secs, 900);
        assert_eq!(config.dispatch_global_max_concurrent_requests, 512);
        assert_eq!(config.dispatch_max_queued_requests, 30);
        assert!(!config.weighted_capacity.enabled);
        assert_eq!(config.credential_warmup_requests, 3);
        // Audit cleanup stays off until an operator turns it on, so upgrades delete nothing.
        assert!(!config.audit_log_retention_enabled);
        assert_eq!(config.audit_log_retention_days, 15);
        // The public pool page stays closed until an operator opens it.
        assert!(!config.public_pool_view_enabled);
        assert_eq!(
            config.public_pool_free_accounts,
            PublicPoolFreeAccounts::Power
        );
        assert_eq!(config.credential_warmup_selection_percent, 5);
        assert_eq!(config.credential_warmup_max_selection_percent, 50);
        assert!(config.payload_guard_enabled);
        assert_eq!(config.payload_guard_mode, PayloadGuardMode::OnTooLong);
        assert_eq!(config.payload_guard_max_bytes, 450 * 1024);
        assert_eq!(
            config.payload_guard_kiro_max_weight,
            KIRO_DEFAULT_MAX_PAYLOAD_WEIGHT
        );
        assert_eq!(config.payload_guard_safety_margin_bytes, 32 * 1024);
        assert!(config.payload_guard_trim_history);
        assert!(config.payload_guard_external_enabled);
        assert!(!config.kiro_cache_point_enabled);
        assert!(config.kiro_cache_point_tools_only);
        assert!(config.kiro_cache_point_record_plan);
        assert!(config.payload_shaping.enabled);
        assert!(config.payload_shaping.truncate_historical_tool_results);
        assert_eq!(
            config.payload_shaping.historical_tool_result_max_chars,
            8_000
        );
        assert_eq!(config.payload_shaping.tool_definitions_budget_bytes, 20_000);
        assert_eq!(config.payload_shaping.web_fetch_body_max_chars, 12_000);
        assert!(!config.payload_shaping.fit_current_payload_to_budget);
        assert!(!config.payload_shaping.truncate_current_user_content);
        assert!(!config.payload_shaping.truncate_current_tool_results);
        assert_eq!(config.scheduler_selection_pressure_weight, 25.0);
        assert_eq!(config.scheduler_total_selection_weight, 0.0);
        assert_eq!(config.scheduler_top_k, 3);
        assert_eq!(config.selection_failure_sample_limit, 20);
        assert!(config.selection_failure_record_enabled);
        assert_eq!(config.prompt_cache_max_entries_per_account, 200);
        assert_eq!(config.prompt_cache_max_entries_global, 20_000);
        assert_eq!(config.prompt_cache_entry_ttl_secs, 86_400);
        assert_eq!(config.prompt_cache_estimated_bytes_limit, 256 * 1024 * 1024);
        assert!(!config.external_pools.external_pools_enabled);
        assert_eq!(
            config.external_pools.external_pool_capacity_mode,
            ExternalPoolCapacityMode::FailFast
        );
        assert_eq!(
            config.external_pools.external_pool_dispatch_max_wait_secs,
            5
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_global_max_concurrent_requests,
            512
        );
        assert_eq!(config.external_pools.external_pool_max_queued_requests, 10);
        assert_eq!(config.external_pools.external_pool_retry_max_attempts, 3);
        assert_eq!(
            config.external_pools.external_pool_retry_status_codes,
            vec![404, 408, 425, 429, 500, 502, 503, 504, 529]
        );
        assert!(config.external_pools.external_pool_retry_on_network_error);
        assert!(config.external_pools.external_pool_retry_on_protocol_error);
        assert_eq!(config.external_pools.external_pool_same_pool_retry_count, 1);
        assert_eq!(
            config
                .external_pools
                .external_pool_same_pool_retry_status_codes,
            vec![408, 425, 429, 500, 502, 503, 504, 529]
        );
        assert_eq!(
            config.external_pools.external_pool_same_pool_retry_delay_ms,
            500
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_transient_failure_priority_penalty,
            20
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_transient_failure_cooldown_threshold,
            0
        );
        assert_eq!(
            config.external_pools.external_pool_max_input_tokens,
            1_000_000
        );
        assert_eq!(
            config.external_pools.external_pool_stream_response_mode,
            ExternalPoolStreamResponseMode::EventPassthrough
        );
        assert!(!config.compression.enabled);
        assert!(config.compression.whitespace_compression);
        assert_eq!(
            config
                .reported_usage
                .policy_for_path("/cc/v1/messages")
                .input
                .max_tokens,
            96
        );
        let cc_policy = config.reported_usage.policy_for_path("/cc/v1/messages");
        assert_eq!(
            cc_policy.cache_creation.mode,
            ReportedUsageFieldMode::SampleTarget
        );
        assert_eq!(cc_policy.cache_creation.target_tokens, 3_000);
        assert_eq!(cc_policy.cache_creation.normal_max_multiplier, 1.2);
        let ha_policy = config.reported_usage.policy_for_path("/ha/v1/messages");
        assert_eq!(ha_policy.input.mode, ReportedUsageFieldMode::SampleMax);
        assert_eq!(ha_policy.input.max_tokens, 96);
        assert!(ha_policy.input.move_delta_to_cache_read);
        assert_eq!(
            ha_policy.cache_creation.mode,
            ReportedUsageFieldMode::Preserve
        );
        assert!(!config.reported_usage.path_overrides.contains_key("/na"));
        assert!(
            config
                .reported_usage
                .policy_for_path("/na/v1/messages")
                .enabled
        );
    }

    #[test]
    fn initial_config_deserialization_uses_scheduler_safe_defaults() {
        let config: Config = serde_json::from_str("{}").unwrap();

        assert_eq!(config.request_admission, RequestAdmissionConfig::default());
        assert_eq!(config.credential_rpm, Some(100));
        assert_eq!(config.credential_max_concurrent_requests, 30);
        assert_eq!(config.credential_info_refresh_concurrency, 3);
        assert_eq!(config.credential_dispatch_max_wait_secs, 5);
        assert_eq!(config.dispatch_global_max_concurrent_requests, 512);
        assert_eq!(config.dispatch_max_queued_requests, 30);
        assert_eq!(
            config
                .external_pools
                .external_pool_global_max_concurrent_requests,
            512
        );
        assert_eq!(config.external_pools.external_pool_max_queued_requests, 10);
        assert_eq!(config.external_pools.external_pool_retry_max_attempts, 3);
        assert_eq!(config.external_pools.external_pool_same_pool_retry_count, 1);
        assert_eq!(
            config
                .external_pools
                .external_pool_transient_failure_priority_penalty,
            20
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_transient_failure_cooldown_threshold,
            0
        );
        assert_eq!(
            config.external_pools.external_pool_dispatch_max_wait_secs,
            5
        );
    }

    #[test]
    fn parse_env_bool_accepts_common_values() {
        assert_eq!(parse_env_bool("true"), Some(true));
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool("YES"), Some(true));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("maybe"), None);
    }

    #[test]
    fn default_prompt_cache_token_amplification_is_configured() {
        let config = Config::default();

        assert_eq!(config.prompt_cache_token_scale, 1.6);
        assert_eq!(config.prompt_cache_max_simulated_input_tokens, 300_000);
        assert_eq!(config.prompt_cache_cap_jitter_min_tokens, 12_000);
        assert_eq!(config.prompt_cache_cap_jitter_max_tokens, 24_000);
        assert_eq!(config.prompt_cache_scale_min_input_tokens, 20_000);
    }

    #[test]
    fn compat_profile_deserializes_from_camel_case_config() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "compatProfile": "anthropic-strict",
                "kiroAgentModeStrategy": "auto"
            }"#,
        )
        .unwrap();

        assert_eq!(config.compat_profile, CompatProfile::AnthropicStrict);
        assert_eq!(config.kiro_agent_mode_strategy, KiroAgentModeStrategy::Auto);
    }

    #[test]
    fn berserk_switches_round_trip_through_camel_case() {
        let config = Config {
            kiro_upstream_region_rotation_enabled: true,
            kiro_region_profile_arn_mismatch_allowed: true,
            local_berserk_mode_enabled: true,
            local_berserk_max_rounds: 7,
            local_berserk_round_delay_ms: 2_500,
            ..Default::default()
        };

        let serialized = serde_json::to_value(&config).unwrap();
        assert_eq!(serialized["kiroUpstreamRegionRotationEnabled"], true);
        assert_eq!(serialized["kiroRegionProfileArnMismatchAllowed"], true);
        assert_eq!(serialized["localBerserkModeEnabled"], true);
        assert_eq!(serialized["localBerserkMaxRounds"], 7);
        assert_eq!(serialized["localBerserkRoundDelayMs"], 2_500);
        // 端点列表已内置，不得再出现在序列化结果里——否则旧前端会把它当成可配项。
        assert!(serialized.get("kiroUpstreamRegionRotation").is_none());

        let restored: Config = serde_json::from_value(serialized).unwrap();
        assert!(restored.kiro_upstream_region_rotation_enabled);
        assert!(restored.kiro_region_profile_arn_mismatch_allowed);
        assert!(restored.local_berserk_mode_enabled);
        assert_eq!(restored.local_berserk_max_rounds, 7);
        assert_eq!(restored.local_berserk_round_delay_ms, 2_500);
    }

    #[test]
    fn berserk_fields_absent_from_stored_config_fall_back_to_disabled_defaults() {
        // 升级场景：老配置文件里没有这几个键，反序列化后必须是「全关」，
        // 否则升级会在用户毫不知情的情况下启用狂暴轮换。
        let config: Config = serde_json::from_str(r#"{"apiKey":"sk-legacy"}"#).unwrap();

        assert!(!config.kiro_upstream_region_rotation_enabled);
        assert!(!config.kiro_region_profile_arn_mismatch_allowed);
        assert!(!config.local_berserk_mode_enabled);
        assert_eq!(config.local_berserk_max_rounds, 1);
        assert_eq!(config.local_berserk_round_delay_ms, 1_000);
    }

    #[test]
    fn request_api_keys_support_legacy_single_key() {
        let config: Config = serde_json::from_str(r#"{"apiKey":" sk-legacy "}"#).unwrap();

        assert_eq!(config.request_api_keys(), vec!["sk-legacy".to_string()]);
    }

    #[test]
    fn managed_request_key_policies_are_additive_and_keep_legacy_keys() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-legacy-primary",
                "apiKeys": ["sk-legacy-extra"],
                "requestAdmission": {
                    "rpm": 300,
                    "maxConcurrentRequests": 32,
                    "maxQueuedRequests": 64,
                    "queueTimeoutMs": 1000
                },
                "requestApiKeyPolicies": [{
                    "apiKey": "sk-managed",
                    "name": "client-a",
                    "enabled": true,
                    "requestAdmission": {
                        "rpm": 120,
                        "maxConcurrentRequests": 5,
                        "maxQueuedRequests": 7,
                        "queueTimeoutMs": 2500
                    }
                }]
            }"#,
        )
        .unwrap();

        assert_eq!(
            config.request_api_keys(),
            vec![
                "sk-legacy-primary".to_string(),
                "sk-legacy-extra".to_string(),
                "sk-managed".to_string(),
            ]
        );
        assert_eq!(config.request_admission, RequestAdmissionConfig::default());
        assert_eq!(config.request_api_key_policies().len(), 1);
        assert_eq!(
            config.request_api_key_policies()[0].request_admission,
            Some(RequestAdmissionConfig {
                rpm: 120,
                max_concurrent_requests: 5,
                max_queued_requests: 7,
                queue_timeout_ms: 2_500,
            })
        );

        let round_trip: Config =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(round_trip.request_api_keys(), config.request_api_keys());
        assert_eq!(
            round_trip.request_api_key_policies(),
            config.request_api_key_policies()
        );
    }

    #[test]
    fn request_admission_has_conservative_defaults_and_explicit_zero_disables() {
        let fresh = Config::default();
        assert_eq!(fresh.request_admission, RequestAdmissionConfig::default());
        assert_eq!(fresh.request_admission.rpm, 300);
        assert_eq!(fresh.request_admission.max_concurrent_requests, 32);
        assert_eq!(fresh.request_admission.max_queued_requests, 64);
        assert_eq!(fresh.request_admission.queue_timeout_ms, 1_000);
        let serialized = serde_json::to_value(&fresh).unwrap();
        assert_eq!(serialized["requestAdmission"]["rpm"], 300);
        assert_eq!(
            serde_json::from_value::<Config>(serialized)
                .unwrap()
                .request_admission,
            fresh.request_admission
        );

        let legacy: Config = serde_json::from_str(r#"{"apiKey":"sk-legacy"}"#).unwrap();
        assert_eq!(legacy.request_admission, RequestAdmissionConfig::default());

        let legacy_null: Config =
            serde_json::from_str(r#"{"apiKey":"sk-legacy","requestAdmission":null}"#).unwrap();
        assert_eq!(
            legacy_null.request_admission,
            RequestAdmissionConfig::default()
        );

        let partial: Config = serde_json::from_str(
            r#"{
                "apiKey":"sk-test",
                "requestAdmission": { "rpm": 0 }
            }"#,
        )
        .unwrap();
        assert_eq!(partial.request_admission.rpm, 0);
        assert_eq!(partial.request_admission.max_concurrent_requests, 32);
        assert_eq!(partial.request_admission.max_queued_requests, 64);
        assert_eq!(partial.request_admission.queue_timeout_ms, 1_000);
        assert!(partial.request_admission.normalized().enabled());

        let queue_only: Config = serde_json::from_str(
            r#"{
                "requestAdmission": {
                    "rpm": 0,
                    "maxConcurrentRequests": 0,
                    "maxQueuedRequests": 64,
                    "queueTimeoutMs": 1000
                }
            }"#,
        )
        .unwrap();
        assert!(!queue_only.request_admission.enabled());
        assert_eq!(
            queue_only.request_admission.normalized(),
            RequestAdmissionConfig::disabled()
        );

        let partial_queue_disabled: Config = serde_json::from_str(
            r#"{
                "requestAdmission": {
                    "rpm": 300,
                    "maxConcurrentRequests": 32,
                    "maxQueuedRequests": 0
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            partial_queue_disabled.request_admission.queue_timeout_ms,
            1_000
        );
        assert_eq!(
            partial_queue_disabled
                .request_admission
                .normalized()
                .queue_timeout_ms,
            0
        );

        let disabled: Config = serde_json::from_str(
            r#"{
                "apiKey":"sk-test",
                "requestAdmission": {
                    "rpm": 0,
                    "maxConcurrentRequests": 0,
                    "maxQueuedRequests": 0,
                    "queueTimeoutMs": 0
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            disabled.request_admission,
            RequestAdmissionConfig::disabled()
        );
        assert!(!disabled.request_admission.enabled());
        assert_eq!(
            disabled.request_admission.normalized(),
            disabled.request_admission
        );
    }

    #[test]
    fn request_admission_rejects_admin_values_above_hard_bounds() {
        let config = RequestAdmissionConfig {
            rpm: MAX_REQUEST_API_KEY_RPM + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());
        assert_eq!(config.normalized().rpm, MAX_REQUEST_API_KEY_RPM);

        let config = RequestAdmissionConfig {
            max_concurrent_requests: MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        let config = RequestAdmissionConfig {
            max_queued_requests: MAX_REQUEST_API_KEY_QUEUED_REQUESTS + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        let config = RequestAdmissionConfig {
            queue_timeout_ms: MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS + 1,
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn request_api_keys_merge_and_deduplicate_primary_and_extra_keys() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-primary",
                "apiKeys": ["sk-extra", "sk-primary", "", " sk-third "]
            }"#,
        )
        .unwrap();

        assert_eq!(
            config.request_api_keys(),
            vec![
                "sk-primary".to_string(),
                "sk-extra".to_string(),
                "sk-third".to_string()
            ]
        );
    }

    #[test]
    fn set_request_api_keys_preserves_legacy_primary_field() {
        let mut config = Config::default();
        config.set_request_api_keys([" sk-a ", "sk-b", "sk-a"]);

        assert_eq!(config.api_key.as_deref(), Some("sk-a"));
        assert_eq!(config.api_keys, vec!["sk-b".to_string()]);
    }

    #[test]
    fn fill_missing_access_keys_from_file_does_not_override_existing_database_keys() {
        let mut database = Config::default();
        database.set_request_api_keys(["sk-db"]);
        database.admin_api_key = Some("sk-admin-db".to_string());
        let mut file = Config::default();
        file.set_request_api_keys(["sk-file"]);
        file.admin_api_key = Some("sk-admin-file".to_string());

        assert!(!database.fill_missing_access_keys_from(&file));
        assert_eq!(database.request_api_keys(), vec!["sk-db".to_string()]);
        assert_eq!(database.admin_api_key.as_deref(), Some("sk-admin-db"));
    }

    #[test]
    fn fill_missing_access_keys_from_file_initializes_historical_database_config() {
        let mut database = Config::default();
        let mut file = Config::default();
        file.set_request_api_keys(["sk-file", "sk-extra"]);
        file.set_request_api_key_policies([RequestApiKeyPolicy {
            usage_limits: Vec::new(),
            api_key: "sk-extra".to_string(),
            name: "file-managed".to_string(),
            enabled: true,
            request_admission: Some(RequestAdmissionConfig {
                max_concurrent_requests: 4,
                ..RequestAdmissionConfig::default()
            }),
            trusted_internal_probe: false,
        }]);
        file.admin_api_key = Some("sk-admin-file".to_string());

        assert!(database.fill_missing_access_keys_from(&file));
        assert_eq!(
            database.request_api_keys(),
            vec!["sk-file".to_string(), "sk-extra".to_string()]
        );
        assert_eq!(
            database.request_api_key_policies(),
            file.request_api_key_policies()
        );
        assert_eq!(database.admin_api_key.as_deref(), Some("sk-admin-file"));
    }

    #[test]
    fn fill_missing_access_keys_does_not_resurrect_removed_managed_key_from_file() {
        let mut database = Config::default();
        database.set_request_api_keys(["sk-legacy"]);
        let mut file = Config::default();
        file.set_request_api_keys(["sk-legacy", "sk-removed"]);
        file.set_request_api_key_policies([RequestApiKeyPolicy {
            usage_limits: Vec::new(),
            api_key: "sk-removed".to_string(),
            name: "stale-file-entry".to_string(),
            enabled: true,
            request_admission: Some(RequestAdmissionConfig::default()),
            trusted_internal_probe: false,
        }]);

        assert!(!database.fill_missing_access_keys_from(&file));
        assert_eq!(
            database.request_api_keys(),
            vec!["sk-legacy".to_string()],
            "database key removal must not be undone by stale file policies"
        );
        assert!(database.request_api_key_policies().is_empty());
    }

    #[test]
    fn external_pool_capacity_mode_deserializes_with_compatible_defaults() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "externalPools": {
                    "externalPoolsEnabled": true,
                    "externalPoolMaxQueuedRequests": 25
                }
            }"#,
        )
        .unwrap();

        assert!(config.external_pools.external_pools_enabled);
        assert!(
            config.external_pools.fallback_on_scheduler_redis_degraded,
            "a config that predates the dedicated flag must retain legacy capacity fallback"
        );
        assert_eq!(
            config.external_pools.external_pool_capacity_mode,
            ExternalPoolCapacityMode::FailFast
        );
        assert_eq!(
            config.external_pools.external_pool_dispatch_max_wait_secs,
            5
        );
        assert_eq!(
            config.external_pools.external_pool_request_timeout_secs,
            180
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_stream_request_timeout_secs,
            0
        );
        assert_eq!(
            config.external_pools.external_pool_stream_idle_timeout_secs,
            180
        );
        assert!(config.external_pools.external_pool_local_rescue_enabled);
        assert!(
            config
                .external_pools
                .external_pool_local_rescue_on_rate_limit
        );
        assert!(config.external_pools.external_pool_local_rescue_on_timeout);
        assert!(config.external_pools.external_pool_local_rescue_on_capacity);
        assert_eq!(
            config
                .external_pools
                .external_pool_local_rescue_max_wait_secs,
            15
        );
        assert!(
            config
                .external_pools
                .external_pool_auto_disable_on_channel_disabled
        );
        assert_eq!(config.external_pools.external_pool_max_queued_requests, 25);
        assert_eq!(
            config.external_pools.external_pool_stream_response_mode,
            ExternalPoolStreamResponseMode::EventPassthrough
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_usage_projection_cost_floor_margin_percent,
            10
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_model_unavailable_cooldown_mode,
            ExternalPoolModelUnavailableCooldownMode::Model
        );
        assert_eq!(
            config
                .external_pools
                .external_pool_model_unavailable_cooldown_secs,
            10
        );

        let wait_config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "externalPools": {
                    "externalPoolCapacityMode": "wait",
                    "externalPoolDispatchMaxWaitSecs": 3,
                    "externalPoolModelUnavailableCooldownMode": "pool",
                    "externalPoolModelUnavailableCooldownSecs": 7
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            wait_config.external_pools.external_pool_capacity_mode,
            ExternalPoolCapacityMode::Wait
        );
        assert_eq!(
            wait_config
                .external_pools
                .external_pool_dispatch_max_wait_secs,
            3
        );
        assert_eq!(
            wait_config
                .external_pools
                .external_pool_model_unavailable_cooldown_mode,
            ExternalPoolModelUnavailableCooldownMode::Pool
        );
        assert_eq!(
            wait_config
                .external_pools
                .external_pool_model_unavailable_cooldown_secs,
            7
        );
    }

    #[test]
    fn external_pool_scheduler_redis_fallback_preserves_explicit_boolean_values() {
        let missing: Config = serde_json::from_value(serde_json::json!({
            "runtimeConfigMigrationVersion": CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION,
            "externalPools": {
                "externalPoolsEnabled": true
            }
        }))
        .unwrap();
        assert!(missing.external_pools.fallback_on_scheduler_redis_degraded);

        let explicit_false: Config = serde_json::from_value(serde_json::json!({
            "runtimeConfigMigrationVersion": CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION,
            "externalPools": {
                "externalPoolsEnabled": true,
                "fallbackOnSchedulerRedisDegraded": false
            }
        }))
        .unwrap();
        assert!(
            !explicit_false
                .external_pools
                .fallback_on_scheduler_redis_degraded
        );

        let explicit_true: Config = serde_json::from_value(serde_json::json!({
            "runtimeConfigMigrationVersion": CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION,
            "externalPools": {
                "externalPoolsEnabled": true,
                "fallbackOnSchedulerRedisDegraded": true
            }
        }))
        .unwrap();
        assert!(
            explicit_true
                .external_pools
                .fallback_on_scheduler_redis_degraded
        );
    }

    #[test]
    fn external_pool_capacity_wait_is_always_bounded() {
        let mut config = ExternalPoolsConfig::default();
        assert_eq!(config.effective_dispatch_max_wait_secs(), 5);

        config.external_pool_dispatch_max_wait_secs = 0;
        assert_eq!(config.effective_dispatch_max_wait_secs(), 5);

        config.external_pool_dispatch_max_wait_secs = 7;
        assert_eq!(config.effective_dispatch_max_wait_secs(), 7);
    }

    #[test]
    fn external_pool_route_policy_defaults_to_allow_all() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "externalPools": {
                    "externalPoolsEnabled": true
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            config.external_pools.external_pool_route_mode,
            ExternalPoolRouteMode::AllowAll
        );
        assert!(
            config
                .external_pools
                .external_pool_route_allowed("/cc/v1/messages")
        );
        assert!(
            config
                .external_pools
                .external_pool_route_allowed("/dfcache/team-a/v1/messages")
        );
        assert!(
            config
                .external_pools
                .local_pool_route_allowed("/cc/v1/messages")
        );
    }

    #[test]
    fn external_pool_route_policy_denies_matching_routes_only() {
        let mut config = ExternalPoolsConfig {
            external_pool_route_mode: ExternalPoolRouteMode::DenyList,
            external_pool_route_rules: vec!["/cc".to_string(), "/dfcache/team-a".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(!config.external_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.external_pool_route_allowed("/dfcache/team-a/v1/messages"));
        assert!(config.external_pool_route_allowed("/v1/messages"));

        config.external_pool_route_rules = vec!["*".to_string()];
        assert!(!config.external_pool_route_allowed("/v1/messages"));
        assert!(!config.external_pool_route_allowed("/ha/v1/messages"));
    }

    #[test]
    fn local_pool_route_policy_denies_matching_routes_only() {
        let mut config = ExternalPoolsConfig {
            local_pool_route_mode: ExternalPoolRouteMode::DenyList,
            local_pool_route_rules: vec!["/cc".to_string(), "/dfcache/team-a".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(!config.local_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.local_pool_route_allowed("/dfcache/team-a/v1/messages"));
        assert!(config.local_pool_route_allowed("/v1/messages"));

        config.local_pool_route_rules = vec!["*".to_string()];
        assert!(!config.local_pool_route_allowed("/v1/messages"));
        assert!(!config.local_pool_route_allowed("/ha/v1/messages"));
    }

    #[test]
    fn external_pool_route_policy_allow_list_requires_a_match() {
        let config = ExternalPoolsConfig {
            external_pool_route_mode: ExternalPoolRouteMode::AllowList,
            external_pool_route_rules: vec!["/ha".to_string(), "/dfcache/team-b".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(config.external_pool_route_allowed("/ha/v1/messages"));
        assert!(config.external_pool_route_allowed("/dfcache/team-b/v1/messages"));
        assert!(!config.external_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.external_pool_route_allowed("/v1/messages"));
    }

    #[test]
    fn local_pool_route_policy_allow_list_requires_a_match() {
        let config = ExternalPoolsConfig {
            local_pool_route_mode: ExternalPoolRouteMode::AllowList,
            local_pool_route_rules: vec!["/ha".to_string(), "/dfcache/team-b".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(config.local_pool_route_allowed("/ha/v1/messages"));
        assert!(config.local_pool_route_allowed("/dfcache/team-b/v1/messages"));
        assert!(!config.local_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.local_pool_route_allowed("/v1/messages"));
    }

    #[test]
    fn external_pool_route_policy_matches_case_insensitively() {
        let config = ExternalPoolsConfig {
            external_pool_route_mode: ExternalPoolRouteMode::AllowList,
            external_pool_route_rules: vec!["/CC/V1".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(config.external_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.external_pool_route_allowed("/ha/v1/messages"));
    }

    #[test]
    fn local_pool_route_policy_matches_case_insensitively() {
        let config = ExternalPoolsConfig {
            local_pool_route_mode: ExternalPoolRouteMode::AllowList,
            local_pool_route_rules: vec!["/CC/V1".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(config.local_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.local_pool_route_allowed("/ha/v1/messages"));
    }

    #[test]
    fn external_pool_route_policy_does_not_match_mid_path_segments() {
        let config = ExternalPoolsConfig {
            external_pool_route_mode: ExternalPoolRouteMode::AllowList,
            external_pool_route_rules: vec!["/v1".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(config.external_pool_route_allowed("/v1/messages"));
        assert!(!config.external_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.external_pool_route_allowed("/ha/v1/messages"));
    }

    #[test]
    fn local_pool_route_policy_does_not_match_mid_path_segments() {
        let config = ExternalPoolsConfig {
            local_pool_route_mode: ExternalPoolRouteMode::AllowList,
            local_pool_route_rules: vec!["/v1".to_string()],
            ..ExternalPoolsConfig::default()
        };

        assert!(config.local_pool_route_allowed("/v1/messages"));
        assert!(!config.local_pool_route_allowed("/cc/v1/messages"));
        assert!(!config.local_pool_route_allowed("/ha/v1/messages"));
    }

    #[test]
    fn external_pool_stream_response_mode_accepts_legacy_capture_value() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "externalPools": {
                    "externalPoolStreamResponseMode": "event_passthrough_capture"
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            config.external_pools.external_pool_stream_response_mode,
            ExternalPoolStreamResponseMode::EventPassthrough
        );
    }

    #[test]
    fn reported_usage_deserializes_from_camel_case_config() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "reportedUsage": {
                    "default": {
                        "finalCacheReadMaxTokens": 800000,
                        "finalCacheCreationMaxTokens": 500000,
                        "input": { "mode": "raw" }
                    },
	                    "pathOverrides": {
	                        "cc": {
	                            "finalCacheReadMaxTokens": 300000,
	                            "finalCacheReadJitterMinTokens": 8000,
	                            "finalCacheReadJitterMaxTokens": 24000,
	                            "finalCacheCreationMaxTokens": 180000,
	                            "finalCacheCreationJitterMinTokens": 9000,
	                            "finalCacheCreationJitterMaxTokens": 21000,
	                            "finalOutputGuardEnabled": false,
	                            "outputUpliftMinTokens": 1000,
	                            "outputUpliftPercent": 50,
	                            "finalOutputMaxTokens": 200000,
	                            "finalOutputJitterMinTokens": 5000,
	                            "finalOutputJitterMaxTokens": 12000,
	                            "input": {
	                                "mode": "sample-max",
	                                "maxTokens": 64,
	                                "moveDeltaToCacheRead": true
                            },
                            "cacheCreation": {
                                "mode": "sample-target",
                                "targetTokens": 2048
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            config
                .reported_usage
                .policy_for_path("/v1/messages")
                .input
                .mode,
            ReportedUsageFieldMode::Raw
        );
        assert_eq!(
            config
                .reported_usage
                .policy_for_path("/v1/messages")
                .final_cache_read_max_tokens,
            800_000
        );
        assert_eq!(
            config
                .reported_usage
                .policy_for_path("/v1/messages")
                .final_cache_creation_max_tokens,
            500_000
        );
        let policy = config.reported_usage.policy_for_path("/cc/v1/messages");
        assert_eq!(policy.final_cache_read_max_tokens, 300_000);
        assert_eq!(policy.final_cache_read_jitter_min_tokens, 8_000);
        assert_eq!(policy.final_cache_read_jitter_max_tokens, 24_000);
        assert_eq!(policy.final_cache_creation_max_tokens, 180_000);
        assert_eq!(policy.final_cache_creation_jitter_min_tokens, 9_000);
        assert_eq!(policy.final_cache_creation_jitter_max_tokens, 21_000);
        assert!(!policy.final_output_guard_enabled);
        assert_eq!(policy.output_uplift_min_tokens, 1_000);
        assert_eq!(policy.output_uplift_percent, 50);
        assert_eq!(policy.final_output_max_tokens, 200_000);
        assert_eq!(policy.final_output_jitter_min_tokens, 5_000);
        assert_eq!(policy.final_output_jitter_max_tokens, 12_000);
        assert_eq!(policy.input.mode, ReportedUsageFieldMode::SampleMax);
        assert_eq!(policy.input.max_tokens, 64);
        assert!(policy.input.move_delta_to_cache_read);
        assert_eq!(
            policy.cache_creation.mode,
            ReportedUsageFieldMode::SampleTarget
        );
        assert_eq!(policy.cache_creation.target_tokens, 2048);
    }

    #[test]
    fn prompt_cache_token_amplification_deserializes_from_camel_case_config() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "promptCacheTokenScale": 1.5,
                "promptCacheMaxSimulatedInputTokens": 200000,
                "promptCacheCapJitterMinTokens": 5000,
                "promptCacheCapJitterMaxTokens": 20000,
                "promptCacheScaleMinInputTokens": 10000
            }"#,
        )
        .unwrap();

        assert_eq!(config.prompt_cache_token_scale, 1.5);
        assert_eq!(config.prompt_cache_max_simulated_input_tokens, 200_000);
        assert_eq!(config.prompt_cache_cap_jitter_min_tokens, 5_000);
        assert_eq!(config.prompt_cache_cap_jitter_max_tokens, 20_000);
        assert_eq!(config.prompt_cache_scale_min_input_tokens, 10_000);
    }

    #[test]
    fn prompt_cache_bounds_and_selection_diagnostics_deserialize_from_camel_case_config() {
        let config: Config = serde_json::from_str(
            r#"{
                "apiKey": "sk-test",
                "selectionFailureSampleLimit": 12,
                "selectionFailureRecordEnabled": false,
                "kiroUpstreamStreamIdleTimeoutSecs": 45,
                "streamKeepaliveIntervalSecs": 12,
                "streamPreOutputHoldSecs": 20,
                "streamFirstOutputTimeoutSecs": 0,
                "kiroCachePointEnabled": true,
                "kiroCachePointToolsOnly": false,
                "kiroCachePointRecordPlan": false,
                "promptCacheMaxEntriesPerAccount": 50,
                "promptCacheMaxEntriesGlobal": 500,
                "promptCacheEntryTtlSecs": 600,
                "promptCacheEstimatedBytesLimit": 1048576
            }"#,
        )
        .unwrap();

        assert_eq!(config.selection_failure_sample_limit, 12);
        assert!(!config.selection_failure_record_enabled);
        assert_eq!(config.kiro_upstream_stream_idle_timeout_secs, 45);
        assert_eq!(config.stream_keepalive_interval_secs, 12);
        assert_eq!(config.stream_pre_output_hold_secs, 20);
        assert_eq!(config.stream_first_output_timeout_secs, 0);
        assert!(config.kiro_cache_point_enabled);
        assert!(!config.kiro_cache_point_tools_only);
        assert!(!config.kiro_cache_point_record_plan);
        assert_eq!(config.prompt_cache_max_entries_per_account, 50);
        assert_eq!(config.prompt_cache_max_entries_global, 500);
        assert_eq!(config.prompt_cache_entry_ttl_secs, 600);
        assert_eq!(config.prompt_cache_estimated_bytes_limit, 1_048_576);
    }

    #[test]
    fn payload_shaping_patch_preserves_unspecified_fields() {
        let base = PayloadShapingConfig {
            enabled: true,
            truncate_historical_tool_results: true,
            historical_tool_result_max_chars: 12_345,
            historical_tool_result_head_lines: 12,
            historical_tool_result_tail_lines: 6,
            discard_historical_thinking: true,
            compress_tool_definitions: true,
            tool_definitions_budget_bytes: 44_000,
            tool_description_max_chars: 3_333,
            tool_schema_annotation_max_chars: 444,
            web_fetch_trim_enabled: true,
            web_fetch_body_max_chars: 8_888,
            fit_current_payload_to_budget: false,
            truncate_current_tool_results: false,
            current_tool_result_max_chars: 77_000,
            truncate_current_user_content: false,
            current_user_content_max_chars: 88_000,
            truncate_current_documents: false,
            current_document_max_chars: 99_000,
            truncate_current_images: false,
            current_images_max_bytes: 111_000,
            oversized_image_handling: OversizedImageHandling::DropWithPlaceholder,
        };

        let patch: PayloadShapingConfigPatch = serde_json::from_value(serde_json::json!({
            "fitCurrentPayloadToBudget": true,
            "currentUserContentMaxChars": 4096,
            "compressToolDefinitions": false
        }))
        .expect("patch");
        let merged = patch.apply_to(base);

        assert!(merged.fit_current_payload_to_budget);
        assert_eq!(merged.current_user_content_max_chars, 4_096);
        assert!(!merged.compress_tool_definitions);
        assert_eq!(merged.historical_tool_result_max_chars, 12_345);
        assert_eq!(merged.tool_definitions_budget_bytes, 44_000);
        assert_eq!(merged.current_images_max_bytes, 111_000);
        assert_eq!(
            merged.oversized_image_handling,
            OversizedImageHandling::DropWithPlaceholder
        );
    }

    #[test]
    fn tool_format_debug_normalization_caps_buffer_memory() {
        let config = ToolFormatDebugConfig {
            channel_capacity: 65_536,
            max_record_bytes: 4 * 1024 * 1024,
            max_records_per_fingerprint: u32::MAX,
            max_records_per_group: u32::MAX,
            max_records_global: u32::MAX,
            max_request_body_records_per_window: u32::MAX,
            ..ToolFormatDebugConfig::default()
        }
        .normalized();

        assert_eq!(config.max_record_bytes, 1024 * 1024);
        assert_eq!(config.channel_capacity, 64);
        assert_eq!(config.max_records_per_fingerprint, 1_000);
        assert_eq!(config.max_records_per_group, 10_000);
        assert_eq!(config.max_records_global, 10_000);
        assert_eq!(config.max_request_body_records_per_window, 100);
    }

    #[test]
    fn reported_usage_default_and_prefix_overrides_match_longest_prefix() {
        let mut reported_usage = ReportedUsageConfig::default();
        reported_usage.path_overrides.insert(
            "/cc/v1".to_string(),
            ReportedUsagePathPolicy {
                input: ReportedUsageFieldPolicy::sample_input_max(32),
                ..ReportedUsagePathPolicy::default()
            },
        );

        assert_eq!(
            reported_usage.policy_for_path("/v1/messages").input.mode,
            ReportedUsageFieldMode::Raw
        );
        assert_eq!(
            reported_usage
                .policy_for_path("/v1/messages")
                .final_cache_read_max_tokens,
            700_000
        );
        assert_eq!(
            reported_usage
                .policy_for_path("/cc/v1/messages")
                .input
                .max_tokens,
            32
        );
        assert_eq!(
            reported_usage.policy_for_path("/cc/other").input.max_tokens,
            96
        );
        assert!(!reported_usage.path_overrides.contains_key("/na"));
        assert!(reported_usage.policy_for_path("/na/v1/messages").enabled);
    }

    #[test]
    fn defined_cache_routes_normalize_and_reject_unsafe_paths() {
        assert_eq!(
            normalize_defined_cache_route("dfcache/CC"),
            Some("/dfcache/cc".to_string())
        );
        assert_eq!(
            normalize_defined_cache_routes(&[
                "/dfcache/aa".to_string(),
                "/dfcache/aa/".to_string(),
                "dfcache/bb".to_string(),
            ]),
            vec!["/dfcache/aa".to_string(), "/dfcache/bb".to_string()]
        );
        assert_eq!(normalize_defined_cache_route("/cc"), None);
        let legacy_route = ["/define", "cache/aa"].concat();
        assert_eq!(normalize_defined_cache_route(&legacy_route), None);
        assert_eq!(normalize_defined_cache_route("/dfcache/a/b"), None);
        assert_eq!(normalize_defined_cache_route("/dfcache/a?b"), None);
    }

    #[test]
    fn cache_policy_resolves_legacy_and_path_overrides_in_order() {
        let mut config = Config::default();
        config.cache_policy.default.simulation = Some(CacheSimulationPolicyPatch {
            target_read_ratio: Some(0.91),
            ..CacheSimulationPolicyPatch::default()
        });
        config.cache_policy.path_overrides.insert(
            "/cc".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::KiroRsTool),
                simulation: Some(CacheSimulationPolicyPatch {
                    enabled: Some(false),
                    token_scale: Some(1.2),
                    ..CacheSimulationPolicyPatch::default()
                }),
                reported_usage: Some(ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::sample_input_max(48),
                    ..ReportedUsagePathPolicy::default()
                }),
                cache_point: Some(CachePointPolicyPatch {
                    enabled: Some(true),
                    ..CachePointPolicyPatch::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let cc = config.cache_policy_for_path("/cc/v1/messages");

        assert_eq!(cc.namespace.as_deref(), Some("/cc"));
        assert_eq!(cc.policy.cache_type, PromptCacheStrategyType::KiroRsTool);
        assert!(!cc.policy.simulation.enabled);
        assert_eq!(cc.policy.simulation.token_scale, 1.0);
        assert_eq!(cc.policy.simulation.target_read_ratio, 0.98);
        assert!(cc.policy.reported_usage.enabled);
        assert_eq!(cc.policy.reported_usage.input.max_tokens, 48);
        assert!(cc.policy.cache_point.enabled);

        let ha = config.cache_policy_for_path("/ha/v1/messages");
        assert_eq!(ha.namespace, None);
        assert_eq!(
            ha.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert!(ha.policy.simulation.enabled);
        assert_eq!(ha.policy.simulation.target_read_ratio, 0.91);
        assert_eq!(ha.policy.reported_usage.input.max_tokens, 96);

        let na = config.cache_policy_for_path("/na/v1/messages");
        assert_eq!(na.namespace, None);
        assert_eq!(na.policy.cache_type, PromptCacheStrategyType::Passthrough);
        assert!(!na.policy.simulation.enabled);
        assert!(!na.policy.creation_control.enabled);
        assert!(!na.policy.cache_point.enabled);

        let unknown = config.cache_policy_for_path("/reports/v1/messages");
        assert_eq!(unknown.namespace, None);
        assert_eq!(unknown.policy.cache_type, PromptCacheStrategyType::NoCache);
        assert!(!unknown.policy.simulation.enabled);
    }

    #[test]
    fn cache_policy_parameter_matrix_applies_each_strategy_semantics() {
        let mut config = Config::default();
        config.cache_policy.default = CacheRoutePolicyPatch {
            simulation: Some(CacheSimulationPolicyPatch {
                target_read_ratio: Some(0.61),
                token_scale: Some(1.1),
                max_simulated_input_tokens: Some(161_000),
                cap_jitter_min_tokens: Some(1_000),
                cap_jitter_max_tokens: Some(9_000),
                scale_min_input_tokens: Some(6_000),
                ..CacheSimulationPolicyPatch::default()
            }),
            creation_control: Some(PromptCacheCreationControlConfig {
                enabled: true,
                scope_mode: PromptCacheCreationControlScopeMode::ConversationModel,
                min_successful_requests_between_creation: 5,
                min_creation_interval_secs: 55,
                min_creation_delta_tokens: 15_000,
                max_creation_tokens_per_event: 25_000,
                creation_budget_window_secs: 155,
                max_creation_tokens_per_window: 75_000,
                expire_after_idle_secs: 1_555,
            }),
            reported_usage: Some(ReportedUsagePathPolicy {
                output: ReportedUsageFieldPolicy::sample_max(222),
                ..ReportedUsagePathPolicy::default()
            }),
            cache_point: Some(CachePointPolicyPatch {
                enabled: Some(true),
                tools_only: Some(true),
                record_plan: Some(true),
            }),
            bounds: Some(CacheBoundsPolicyPatch {
                max_entries_per_account: Some(11),
                max_entries_global: Some(111),
                entry_ttl_secs: Some(1_111),
                estimated_bytes_limit: Some(11_111),
            }),
            ..CacheRoutePolicyPatch::default()
        };
        config.cache_policy.current_high_cache = CacheRoutePolicyPatch {
            simulation: Some(CacheSimulationPolicyPatch {
                token_scale: Some(1.7),
                cap_jitter_min_tokens: Some(2_000),
                ..CacheSimulationPolicyPatch::default()
            }),
            cache_point: Some(CachePointPolicyPatch {
                tools_only: Some(false),
                ..CachePointPolicyPatch::default()
            }),
            ..CacheRoutePolicyPatch::default()
        };
        config.cache_policy.path_overrides.insert(
            "/matrix".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                route_namespace: None,
                simulation: Some(CacheSimulationPolicyPatch {
                    enabled: Some(true),
                    target_read_ratio: Some(0.77),
                    max_simulated_input_tokens: Some(177_000),
                    scale_min_input_tokens: Some(17_000),
                    ..CacheSimulationPolicyPatch::default()
                }),
                creation_control: Some(PromptCacheCreationControlConfig {
                    enabled: true,
                    scope_mode: PromptCacheCreationControlScopeMode::CredentialConversationModel,
                    min_successful_requests_between_creation: 3,
                    min_creation_interval_secs: 33,
                    min_creation_delta_tokens: 13_000,
                    max_creation_tokens_per_event: 23_000,
                    creation_budget_window_secs: 133,
                    max_creation_tokens_per_window: 73_000,
                    expire_after_idle_secs: 1_333,
                }),
                reported_usage: Some(ReportedUsagePathPolicy {
                    final_cache_read_max_tokens: 333_000,
                    input: ReportedUsageFieldPolicy::sample_input_max(333),
                    output: ReportedUsageFieldPolicy::sample_target(444),
                    cache_read: ReportedUsageFieldPolicy::sample_max(55_000),
                    cache_creation: ReportedUsageFieldPolicy::sample_target_with_multiplier(
                        6_000, 1.4,
                    ),
                    ..ReportedUsagePathPolicy::default()
                }),
                cache_point: Some(CachePointPolicyPatch {
                    enabled: Some(true),
                    tools_only: Some(false),
                    record_plan: Some(false),
                }),
                bounds: Some(CacheBoundsPolicyPatch {
                    max_entries_per_account: Some(7),
                    max_entries_global: Some(70),
                    entry_ttl_secs: Some(700),
                    estimated_bytes_limit: Some(7_000),
                }),
                kiro_rs_tool: Some(KiroRsToolCachePolicyPatch {
                    coverage_ratio: Some(0.7),
                    max_coverage_tokens: Some(70_000),
                    incremental_create_enabled: Some(false),
                    max_new_creation_tokens_per_request: Some(7_000),
                    cache_current_user_stable_prefix: Some(true),
                    current_user_stable_prefix_max_tokens: Some(700),
                    ..Default::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );
        config.cache_policy.path_overrides.insert(
            "/plain".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::NoCache),
                route_namespace: None,
                simulation: Some(CacheSimulationPolicyPatch {
                    enabled: Some(true),
                    target_read_ratio: Some(0.88),
                    token_scale: Some(2.0),
                    ..CacheSimulationPolicyPatch::default()
                }),
                creation_control: Some(PromptCacheCreationControlConfig::default()),
                reported_usage: Some(ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::sample_input_max(111),
                    output: ReportedUsageFieldPolicy::sample_max(22),
                    ..ReportedUsagePathPolicy::default()
                }),
                cache_point: Some(CachePointPolicyPatch {
                    enabled: Some(true),
                    tools_only: Some(false),
                    record_plan: Some(true),
                }),
                bounds: Some(CacheBoundsPolicyPatch {
                    max_entries_per_account: Some(2),
                    max_entries_global: Some(20),
                    entry_ttl_secs: Some(200),
                    estimated_bytes_limit: Some(2_000),
                }),
                kiro_rs_tool: Some(KiroRsToolCachePolicyPatch {
                    coverage_ratio: Some(0.2),
                    ..KiroRsToolCachePolicyPatch::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );
        config.cache_policy.path_overrides.insert(
            "/tool-matrix".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::KiroRsTool),
                route_namespace: None,
                simulation: Some(CacheSimulationPolicyPatch {
                    enabled: Some(true),
                    token_scale: Some(2.5),
                    ..CacheSimulationPolicyPatch::default()
                }),
                creation_control: Some(PromptCacheCreationControlConfig::default()),
                reported_usage: Some(ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::sample_input_max(123),
                    ..ReportedUsagePathPolicy::default()
                }),
                cache_point: Some(CachePointPolicyPatch {
                    enabled: Some(true),
                    tools_only: Some(false),
                    record_plan: Some(true),
                }),
                bounds: Some(CacheBoundsPolicyPatch {
                    max_entries_per_account: Some(5),
                    max_entries_global: Some(50),
                    entry_ttl_secs: Some(500),
                    estimated_bytes_limit: Some(5_000),
                }),
                kiro_rs_tool: Some(KiroRsToolCachePolicyPatch {
                    coverage_ratio: Some(0.5),
                    max_coverage_tokens: Some(50_000),
                    incremental_create_enabled: Some(false),
                    max_new_creation_tokens_per_request: Some(5_000),
                    cache_current_user_stable_prefix: Some(true),
                    current_user_stable_prefix_max_tokens: Some(500),
                    ..Default::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let high = config.cache_policy_for_path("/matrix/v1/messages");
        assert_eq!(high.namespace.as_deref(), Some("/matrix"));
        assert_eq!(
            high.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert!(high.policy.simulation.enabled);
        assert_eq!(high.policy.simulation.target_read_ratio, 0.77);
        assert_eq!(high.policy.simulation.token_scale, 1.7);
        assert_eq!(high.policy.simulation.max_simulated_input_tokens, 177_000);
        assert_eq!(high.policy.simulation.cap_jitter_min_tokens, 2_000);
        assert_eq!(high.policy.simulation.cap_jitter_max_tokens, 9_000);
        assert_eq!(high.policy.simulation.scale_min_input_tokens, 17_000);
        assert_eq!(
            high.policy.creation_control.scope_mode,
            PromptCacheCreationControlScopeMode::CredentialConversationModel
        );
        assert_eq!(
            high.policy
                .creation_control
                .min_successful_requests_between_creation,
            3
        );
        assert_eq!(high.policy.creation_control.min_creation_interval_secs, 33);
        assert_eq!(
            high.policy.creation_control.min_creation_delta_tokens,
            13_000
        );
        assert_eq!(
            high.policy.creation_control.max_creation_tokens_per_event,
            23_000
        );
        assert_eq!(
            high.policy.creation_control.creation_budget_window_secs,
            133
        );
        assert_eq!(
            high.policy.creation_control.max_creation_tokens_per_window,
            73_000
        );
        assert_eq!(high.policy.creation_control.expire_after_idle_secs, 1_333);
        assert_eq!(
            high.policy.reported_usage.input.mode,
            ReportedUsageFieldMode::SampleMax
        );
        assert_eq!(high.policy.reported_usage.input.max_tokens, 333);
        assert_eq!(
            high.policy.reported_usage.output.mode,
            ReportedUsageFieldMode::SampleTarget
        );
        assert_eq!(high.policy.reported_usage.output.target_tokens, 444);
        assert_eq!(high.policy.reported_usage.cache_read.max_tokens, 55_000);
        assert_eq!(
            high.policy.reported_usage.cache_creation.target_tokens,
            6_000
        );
        assert_eq!(
            high.policy
                .reported_usage
                .cache_creation
                .normal_max_multiplier,
            1.4
        );
        assert_eq!(
            high.policy.reported_usage.final_cache_read_max_tokens,
            333_000
        );
        assert!(high.policy.cache_point.enabled);
        assert!(!high.policy.cache_point.tools_only);
        assert!(!high.policy.cache_point.record_plan);
        assert_eq!(high.policy.bounds.max_entries_per_account, 7);
        assert_eq!(high.policy.bounds.max_entries_global, 70);
        assert_eq!(high.policy.bounds.entry_ttl_secs, 700);
        assert_eq!(high.policy.bounds.estimated_bytes_limit, 7_000);
        assert_eq!(high.policy.kiro_rs_tool.coverage_ratio, 0.7);
        assert_eq!(high.policy.kiro_rs_tool.max_coverage_tokens, 70_000);
        assert!(!high.policy.kiro_rs_tool.incremental_create_enabled);
        assert_eq!(
            high.policy.kiro_rs_tool.max_new_creation_tokens_per_request,
            7_000
        );
        assert!(high.policy.kiro_rs_tool.cache_current_user_stable_prefix);
        assert_eq!(
            high.policy
                .kiro_rs_tool
                .current_user_stable_prefix_max_tokens,
            700
        );

        let plain = config.cache_policy_for_path("/plain/v1/messages");
        assert_eq!(plain.namespace, None);
        assert_eq!(plain.policy.cache_type, PromptCacheStrategyType::NoCache);
        assert!(!plain.policy.simulation.enabled);
        assert_ne!(plain.policy.simulation.token_scale, 2.0);
        assert!(!plain.policy.creation_control.enabled);
        assert!(!plain.policy.cache_point.enabled);
        assert!(!plain.policy.reported_usage.enabled);
        assert_eq!(
            plain.policy.reported_usage.input.mode,
            ReportedUsageFieldMode::Raw
        );
        assert_eq!(
            plain.policy.reported_usage.output.mode,
            ReportedUsageFieldMode::Raw
        );
        assert_ne!(plain.policy.bounds.max_entries_per_account, 2);
        assert_ne!(plain.policy.kiro_rs_tool.coverage_ratio, 0.2);

        let tool = config.cache_policy_for_path("/tool-matrix/v1/messages");
        assert_eq!(tool.namespace.as_deref(), Some("/tool-matrix"));
        assert_eq!(tool.policy.cache_type, PromptCacheStrategyType::KiroRsTool);
        assert!(!tool.policy.simulation.enabled);
        assert_eq!(tool.policy.simulation.token_scale, 1.0);
        assert!(!tool.policy.creation_control.enabled);
        assert!(tool.policy.reported_usage.enabled);
        assert_eq!(tool.policy.reported_usage.input.max_tokens, 123);
        assert!(tool.policy.cache_point.enabled);
        assert!(!tool.policy.cache_point.tools_only);
        assert!(tool.policy.cache_point.record_plan);
        assert_eq!(tool.policy.bounds.max_entries_per_account, 5);
        assert_eq!(tool.policy.bounds.max_entries_global, 50);
        assert_eq!(tool.policy.bounds.entry_ttl_secs, 500);
        assert_eq!(tool.policy.bounds.estimated_bytes_limit, 5_000);
        assert_eq!(tool.policy.kiro_rs_tool.coverage_ratio, 0.5);
        assert_eq!(tool.policy.kiro_rs_tool.max_coverage_tokens, 50_000);
        assert!(!tool.policy.kiro_rs_tool.incremental_create_enabled);
        assert_eq!(
            tool.policy.kiro_rs_tool.max_new_creation_tokens_per_request,
            5_000
        );
        assert!(tool.policy.kiro_rs_tool.cache_current_user_stable_prefix);
        assert_eq!(
            tool.policy
                .kiro_rs_tool
                .current_user_stable_prefix_max_tokens,
            500
        );
    }

    #[test]
    fn cache_policy_keeps_legacy_reported_usage_path_override_after_template_refactor() {
        let current_high_cache_reported_usage = ReportedUsagePathPolicy {
            input: ReportedUsageFieldPolicy::raw(),
            ..ReportedUsagePathPolicy::default()
        };
        let mut config = Config {
            reported_usage: ReportedUsageConfig {
                default: ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::raw(),
                    ..ReportedUsagePathPolicy::default()
                },
                path_overrides: [(
                    "/ha".to_string(),
                    ReportedUsagePathPolicy {
                        input: ReportedUsageFieldPolicy::sample_input_max(500),
                        cache_creation: ReportedUsageFieldPolicy::sample_target(150_000),
                        ..ReportedUsagePathPolicy::default()
                    },
                )]
                .into_iter()
                .collect(),
            },
            cache_policy: CachePolicyConfig {
                default: CacheRoutePolicyPatch {
                    cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                    reported_usage: Some(current_high_cache_reported_usage.clone()),
                    ..CacheRoutePolicyPatch::default()
                },
                current_high_cache: CacheRoutePolicyPatch {
                    cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                    reported_usage: Some(current_high_cache_reported_usage),
                    ..CacheRoutePolicyPatch::default()
                },
                path_overrides: [(
                    "/ha".to_string(),
                    CacheRoutePolicyPatch {
                        cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                        ..CacheRoutePolicyPatch::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..CachePolicyConfig::default()
            },
            ..Config::default()
        };

        let ha = config.cache_policy_for_path("/ha/v1/messages");
        assert_eq!(
            ha.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(
            ha.policy.reported_usage.input.mode,
            ReportedUsageFieldMode::SampleMax
        );
        assert_eq!(ha.policy.reported_usage.input.max_tokens, 500);
        assert_eq!(
            ha.policy.reported_usage.cache_creation.mode,
            ReportedUsageFieldMode::SampleTarget
        );
        assert_eq!(
            ha.policy.reported_usage.cache_creation.target_tokens,
            150_000
        );

        config.cache_policy.path_overrides.insert(
            "/ha".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                reported_usage: Some(ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::sample_input_max(42),
                    ..ReportedUsagePathPolicy::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let explicit_ha = config.cache_policy_for_path("/ha/v1/messages");
        assert_eq!(explicit_ha.policy.reported_usage.input.max_tokens, 42);
    }

    #[test]
    fn cache_policy_preserves_cache_type_only_override() {
        let mut config = Config::default();
        config.cache_policy.path_overrides.insert(
            "/tool".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::KiroRsTool),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let normalized = config.cache_policy.normalized();
        assert!(normalized.path_overrides.contains_key("/tool"));

        let resolved = config.cache_policy_for_path("/tool/v1/messages");
        assert_eq!(resolved.namespace.as_deref(), Some("/tool"));
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::KiroRsTool
        );
        assert!(!resolved.policy.reported_usage.enabled);
        assert!(
            !resolved
                .policy
                .reported_usage
                .skip_non_stream_usage_projection
        );

        let inherited = config.cache_policy_for_path("/cc/v1/messages");
        assert_eq!(inherited.namespace, None);
        assert_eq!(
            inherited.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
    }

    #[test]
    fn kiro_rs_tool_cache_policy_defaults_match_current_behavior() {
        let policy = KiroRsToolCachePolicy::default();

        assert_eq!(policy.coverage_ratio, 1.0);
        assert_eq!(policy.max_coverage_tokens, 0);
        assert!(policy.incremental_create_enabled);
        assert_eq!(policy.max_new_creation_tokens_per_request, 0);
        assert!(!policy.cache_current_user_stable_prefix);
        assert_eq!(policy.current_user_stable_prefix_max_tokens, 0);
        assert_eq!(policy.reported_input_min_tokens, 32);
        assert_eq!(policy.reported_input_max_tokens, 4_096);
    }

    #[test]
    fn stable_segment_cache_policy_defaults_match_design() {
        let policy = StableSegmentCachePolicy::default();

        assert_eq!(policy.coverage_ratio, 0.9);
        assert_eq!(policy.max_coverage_tokens, 120_000);
        assert_eq!(policy.min_total_input_tokens, 4_096);
        assert_eq!(policy.min_segment_tokens, 1_024);
        assert!(policy.incremental_create_enabled);
        assert_eq!(policy.max_new_creation_tokens_per_request, 30_000);
        assert!(policy.include_tools);
        assert!(policy.include_system);
        assert!(policy.include_history);
        assert_eq!(policy.history_message_limit, 40);
        assert!(policy.honor_explicit_cache_control);
        assert!(policy.auto_cache_system);
        assert!(policy.auto_cache_tools);
        assert!(policy.auto_cache_history_message_ends);
        assert!(!policy.cache_current_user_stable_prefix);
        assert_eq!(policy.current_user_stable_prefix_max_tokens, 0);
        assert_eq!(policy.default_ttl_secs, 300);
        assert_eq!(policy.extended_ttl_secs, 3_600);
        assert_eq!(policy.reported_input_min_tokens, 32);
        assert_eq!(policy.reported_input_max_tokens, 256);
    }

    #[test]
    fn stable_segment_cache_amplification_defaults_are_disabled() {
        let policy = StableSegmentCachePolicy::default();
        assert_eq!(policy.token_scale, 1.0);
        assert!(!policy.amplifies_cache());
        assert!(!policy.uplifts_output());
        assert_eq!(policy.final_cache_read_max_tokens, 0);
        assert_eq!(policy.final_cache_creation_max_tokens, 0);
        assert_eq!(policy.final_output_max_tokens, 0);
    }

    #[test]
    fn stable_segment_cache_amplification_fields_patch_and_normalize() {
        let patch: StableSegmentCachePolicyPatch = serde_json::from_value(serde_json::json!({
            "tokenScale": 2.5,
            "maxSimulatedInputTokens": 300000,
            "capJitterMinTokens": 20000,
            "capJitterMaxTokens": 10000,
            "scaleMinInputTokens": 8000,
            "outputUpliftPercent": 150,
            "outputUpliftMinTokens": 600,
            "finalCacheReadMaxTokens": 400000,
            "finalCacheReadJitterMinTokens": 1000,
            "finalCacheReadJitterMaxTokens": 5000,
            "finalCacheCreationMaxTokens": 60000,
            "finalOutputMaxTokens": 32000
        }))
        .expect("deserialize patch");
        assert!(
            patch.validate_raw("stableSegment").is_err(),
            "capJitter 最小值大于最大值应拒绝"
        );

        let policy = patch.apply_to(StableSegmentCachePolicy::default());
        assert_eq!(policy.token_scale, 2.5);
        assert!(policy.amplifies_cache());
        assert_eq!(policy.max_simulated_input_tokens, 300_000);
        assert_eq!(
            (policy.cap_jitter_min_tokens, policy.cap_jitter_max_tokens),
            (10_000, 20_000)
        );
        assert_eq!(policy.scale_min_input_tokens, 8_000);
        assert_eq!(policy.output_uplift_percent, 150);
        assert_eq!(policy.output_uplift_min_tokens, 600);
        assert_eq!(policy.final_cache_read_max_tokens, 400_000);
        assert_eq!(policy.final_cache_creation_max_tokens, 60_000);
        assert_eq!(policy.final_output_max_tokens, 32_000);
        assert!(policy.validate("stableSegment").is_ok());
    }

    #[test]
    fn stable_segment_cache_amplification_rejects_out_of_range_values() {
        for (field, value) in [
            ("tokenScale", serde_json::json!(3.5)),
            ("tokenScale", serde_json::json!(0.5)),
            ("outputUpliftPercent", serde_json::json!(250)),
            ("finalCacheReadMaxTokens", serde_json::json!(-1)),
            ("scaleMinInputTokens", serde_json::json!(-5)),
        ] {
            let patch: StableSegmentCachePolicyPatch =
                serde_json::from_value(serde_json::json!({ field: value })).expect("deserialize");
            assert!(
                patch.validate_raw("stableSegment").is_err(),
                "{field} 越界应拒绝"
            );
        }
        let normalized = StableSegmentCachePolicy {
            token_scale: 9.0,
            output_uplift_percent: 900,
            ..StableSegmentCachePolicy::default()
        }
        .normalized();
        assert_eq!(normalized.token_scale, 3.0);
        assert_eq!(normalized.output_uplift_percent, 200);
    }

    #[test]
    fn stable_segment_cache_policy_deserializes_template_and_path_patch() {
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "cachePolicy": {
                "stableSegmentCache": {
                    "reportedUsage": {
                        "skipNonStreamUsageProjection": true
                    },
                    "stableSegment": {
                        "coverageRatio": 0.8,
                        "maxCoverageTokens": 90000,
                        "minTotalInputTokens": 3000,
                        "minSegmentTokens": 700,
                        "historyMessageLimit": 20,
                        "reportedInputMaxTokens": 192
                    }
                },
                "pathOverrides": {
                    "/dfcache/stable": {
                        "cacheType": "stable_segment_cache",
                        "routeNamespace": true,
                        "stableSegment": {
                            "coverageRatio": 0.6,
                            "maxNewCreationTokensPerRequest": 12000,
                            "reportedInputMinTokens": 48
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        config.cache_policy = config
            .cache_policy
            .with_builtin_path_defaults()
            .with_legacy_defined_cache_route_defaults(&config.defined_cache_routes)
            .normalized();

        let builtin = config.cache_policy_for_path("/cc/v1/messages");
        assert_eq!(
            builtin.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );

        let resolved = config.cache_policy_for_path("/dfcache/stable/v1/messages");
        assert_eq!(resolved.namespace.as_deref(), Some("/dfcache/stable"));
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::StableSegmentCache
        );
        assert!(!resolved.policy.simulation.enabled);
        assert!(!resolved.policy.creation_control.enabled);
        assert!(
            resolved
                .policy
                .reported_usage
                .skip_non_stream_usage_projection
        );
        assert_eq!(resolved.policy.stable_segment.coverage_ratio, 0.6);
        assert_eq!(resolved.policy.stable_segment.max_coverage_tokens, 90_000);
        assert_eq!(resolved.policy.stable_segment.min_total_input_tokens, 3_000);
        assert_eq!(resolved.policy.stable_segment.min_segment_tokens, 700);
        assert_eq!(resolved.policy.stable_segment.history_message_limit, 20);
        assert_eq!(
            resolved
                .policy
                .stable_segment
                .max_new_creation_tokens_per_request,
            12_000
        );
        assert_eq!(resolved.policy.stable_segment.reported_input_min_tokens, 48);
        assert_eq!(
            resolved.policy.stable_segment.reported_input_max_tokens,
            192
        );
    }

    #[test]
    fn kiro_rs_tool_plus_policy_resolves_template_and_path_override() {
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "cachePolicy": {
                "kiroRsToolPlus": {
                    "hitShaping": { "enabled": true },
                    "kiroRsToolPlus": {
                        "coverageRatio": 0.8,
                        "shaping": { "cacheRead": { "multiplier": 2.5 } }
                    }
                },
                "pathOverrides": {
                    "/plus": { "cacheType": "kiro_rs_tool_plus" },
                    "/plus-custom": {
                        "cacheType": "kiro_rs_tool_plus",
                        "kiroRsToolPlus": {
                            "creationFrequency": { "enabled": true, "minSuccessfulRequestsBetweenCreation": 5 },
                            "suppressedCreationTarget": "cache_read",
                            "shaping": { "cacheCreation": { "multiplier": 3, "maxTokens": 50000 } },
                            "nonStream": { "mode": "raw" },
                            "smallRequest": { "enabled": true, "maxInputTokens": 2048, "disableCache": true }
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        config.cache_policy = config.cache_policy.normalized();
        config
            .cache_policy
            .validate(config.legacy_cache_route_policy_default())
            .expect("valid plus policy");

        let template = config.cache_policy_for_path("/plus/v1/messages");
        assert_eq!(template.namespace.as_deref(), Some("/plus"));
        assert_eq!(
            template.policy.cache_type,
            PromptCacheStrategyType::KiroRsToolPlus
        );
        assert_eq!(template.policy.kiro_rs_tool_plus.coverage_ratio, 0.8);
        assert_eq!(
            template
                .policy
                .kiro_rs_tool_plus
                .shaping
                .cache_read
                .multiplier,
            2.5
        );
        // Plus 策略自带整形，不叠加 hitShaping / reportedUsage。
        assert!(!template.policy.hit_shaping.enabled);
        assert!(!template.policy.reported_usage.enabled);

        let custom = config.cache_policy_for_path("/plus-custom/v1/messages");
        let plus = custom.policy.kiro_rs_tool_plus;
        assert!(plus.creation_frequency.enabled);
        assert_eq!(
            plus.creation_frequency
                .min_successful_requests_between_creation,
            5
        );
        assert_eq!(
            plus.suppressed_creation_target,
            SuppressedCreationTarget::CacheRead
        );
        assert_eq!(plus.shaping.cache_creation.multiplier, 3.0);
        assert_eq!(plus.shaping.cache_creation.max_tokens, 50_000);
        // 路径级参数整体替换模板。
        assert_eq!(plus.shaping.cache_read.multiplier, 1.0);
        assert_eq!(
            plus.non_stream.mode,
            crate::model::kiro_rs_tool_plus::UsageShapingProfileMode::Raw
        );
        assert!(plus.small_request.enabled && plus.small_request.disable_cache);
        assert_eq!(plus.small_request.max_input_tokens, 2_048);
    }

    #[test]
    fn bounded_high_cache_policy_resolves_own_template_and_path_override() {
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "cachePolicy": {
                "default": { "hitShaping": { "enabled": true, "minCostRatio": 0.9 } },
                "currentHighCache": { "hitShaping": { "targetHitRatio": 0.6 } },
                "boundedHighCache": {
                    "simulation": { "enabled": true, "tokenScale": 2.0 },
                    "hitShaping": { "enabled": true, "targetHitRatio": 0.95, "minCostRatio": 0.3 }
                },
                "pathOverrides": {
                    "/bounded": { "cacheType": "bounded_high_cache" },
                    "/bounded-custom": {
                        "cacheType": "bounded_high_cache",
                        "hitShaping": { "maxReadMultiplier": 5.0 },
                        "reportedUsage": {
                            "input": { "mode": "sample-max", "maxTokens": 500 }
                        }
                    },
                    "/current": { "cacheType": "current_high_cache" }
                }
            }
        }))
        .expect("deserialize config");
        config.cache_policy = config.cache_policy.normalized();
        config
            .cache_policy
            .validate(config.legacy_cache_route_policy_default())
            .expect("valid bounded policy");

        let template = config.cache_policy_for_path("/bounded/v1/messages");
        assert_eq!(
            template.policy.cache_type,
            PromptCacheStrategyType::BoundedHighCache
        );
        assert!(template.policy.cache_type.uses_high_cache_simulation());
        // 只取自己的模板，不继承 default / currentHighCache。
        assert_eq!(template.policy.hit_shaping.target_hit_ratio, 0.95);
        assert_eq!(template.policy.hit_shaping.min_cost_ratio, 0.3);
        assert_eq!(template.policy.simulation.token_scale, 2.0);

        let custom = config.cache_policy_for_path("/bounded-custom/v1/messages");
        assert_eq!(custom.namespace.as_deref(), Some("/bounded-custom"));
        assert_eq!(custom.policy.hit_shaping.max_read_multiplier, 5.0);
        assert_eq!(custom.policy.hit_shaping.target_hit_ratio, 0.95);
        assert_eq!(custom.policy.reported_usage.input.max_tokens, 500);

        // current_high_cache 不受新模板影响。
        let current = config.cache_policy_for_path("/current/v1/messages");
        assert_eq!(
            current.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(current.policy.hit_shaping.target_hit_ratio, 0.6);
        assert_eq!(current.policy.hit_shaping.min_cost_ratio, 0.9);

        let serialized = serde_json::to_value(PromptCacheStrategyType::BoundedHighCache)
            .expect("serialize strategy");
        assert_eq!(serialized, serde_json::json!("bounded_high_cache"));
    }

    #[test]
    fn kiro_rs_tool_plus_policy_rejects_invalid_path_override() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "cachePolicy": {
                "pathOverrides": {
                    "/plus": {
                        "cacheType": "kiro_rs_tool_plus",
                        "kiroRsToolPlus": {
                            "shaping": { "output": { "minTokens": 10, "maxTokens": 5 } }
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        let err = config
            .cache_policy
            .validate(config.legacy_cache_route_policy_default())
            .expect_err("min > max should fail");
        assert!(err.contains("kiroRsToolPlus.shaping.output"), "{err}");
    }

    #[test]
    fn kiro_rs_tool_cache_policy_deserializes_template_and_path_patch() {
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "cachePolicy": {
                "kiroRsTool": {
                    "reportedUsage": {
                        "skipNonStreamUsageProjection": true
                    },
                    "kiroRsTool": {
                        "coverageRatio": 0.75,
                        "maxCoverageTokens": 12000,
                        "incrementalCreateEnabled": true,
                        "maxNewCreationTokensPerRequest": 3000,
                        "cacheCurrentUserStablePrefix": true,
                        "currentUserStablePrefixMaxTokens": 1500,
                        "reportedInputMinTokens": 64,
                        "reportedInputMaxTokens": 2048
                    }
                },
                "pathOverrides": {
                    "/dfcache/kiro-param": {
                        "cacheType": "kiro_rs_tool",
                        "kiroRsTool": {
                            "coverageRatio": 0.5,
                            "maxNewCreationTokensPerRequest": 1000,
                            "reportedInputMinTokens": 128
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");
        config.cache_policy = config
            .cache_policy
            .with_builtin_path_defaults()
            .with_legacy_defined_cache_route_defaults(&config.defined_cache_routes)
            .normalized();

        let template = config.cache_policy_for_path("/cc/v1/messages");
        assert_eq!(
            template.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );

        let resolved = config.cache_policy_for_path("/dfcache/kiro-param/v1/messages");
        assert_eq!(resolved.namespace.as_deref(), Some("/dfcache/kiro-param"));
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::KiroRsTool
        );
        assert!(
            resolved
                .policy
                .reported_usage
                .skip_non_stream_usage_projection
        );
        assert_eq!(resolved.policy.kiro_rs_tool.coverage_ratio, 0.5);
        assert_eq!(resolved.policy.kiro_rs_tool.max_coverage_tokens, 12_000);
        assert_eq!(
            resolved
                .policy
                .kiro_rs_tool
                .max_new_creation_tokens_per_request,
            1_000
        );
        assert!(
            resolved
                .policy
                .kiro_rs_tool
                .cache_current_user_stable_prefix
        );
        assert_eq!(
            resolved
                .policy
                .kiro_rs_tool
                .current_user_stable_prefix_max_tokens,
            1_500
        );
        assert_eq!(resolved.policy.kiro_rs_tool.reported_input_min_tokens, 128);
        assert_eq!(
            resolved.policy.kiro_rs_tool.reported_input_max_tokens,
            2_048
        );
    }

    #[test]
    fn kiro_rs_tool_cache_policy_rejects_invalid_values() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "cachePolicy": {
                "pathOverrides": {
                    "/dfcache/bad": {
                        "cacheType": "kiro_rs_tool",
                        "kiroRsTool": {
                            "coverageRatio": 1.5
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");

        let err = config
            .cache_policy
            .validate(config.legacy_cache_route_policy_default())
            .expect_err("invalid coverage ratio should fail");
        assert!(err.contains("coverageRatio"));

        let invalid_range: Config = serde_json::from_value(serde_json::json!({
            "cachePolicy": {
                "pathOverrides": {
                    "/dfcache/bad-range": {
                        "cacheType": "kiro_rs_tool",
                        "kiroRsTool": {
                            "reportedInputMinTokens": 4096,
                            "reportedInputMaxTokens": 32
                        }
                    }
                }
            }
        }))
        .expect("deserialize config");

        let err = invalid_range
            .cache_policy
            .validate(invalid_range.legacy_cache_route_policy_default())
            .expect_err("invalid reported input range should fail");
        assert!(err.contains("reportedInputMinTokens"));
    }

    #[test]
    fn cache_policy_resolves_path_creation_control_override() {
        let mut config = Config {
            prompt_cache_creation_control: PromptCacheCreationControlConfig {
                enabled: true,
                scope_mode: PromptCacheCreationControlScopeMode::ConversationModel,
                min_successful_requests_between_creation: 7,
                min_creation_interval_secs: 120,
                min_creation_delta_tokens: 30000,
                max_creation_tokens_per_event: 40000,
                creation_budget_window_secs: 600,
                max_creation_tokens_per_window: 200000,
                expire_after_idle_secs: 7200,
            },
            ..Config::default()
        };
        config.cache_policy.path_overrides.insert(
            "/dfcache/team-a".to_string(),
            CacheRoutePolicyPatch {
                creation_control: Some(PromptCacheCreationControlConfig {
                    enabled: true,
                    scope_mode: PromptCacheCreationControlScopeMode::CredentialConversationModel,
                    min_successful_requests_between_creation: 2,
                    min_creation_interval_secs: 30,
                    min_creation_delta_tokens: 8000,
                    max_creation_tokens_per_event: 12000,
                    creation_budget_window_secs: 180,
                    max_creation_tokens_per_window: 50000,
                    expire_after_idle_secs: 900,
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let overridden = config.cache_policy_for_path("/dfcache/team-a/v1/messages");
        assert_eq!(overridden.namespace.as_deref(), Some("/dfcache/team-a"));
        assert_eq!(
            overridden.policy.creation_control.scope_mode,
            PromptCacheCreationControlScopeMode::CredentialConversationModel
        );
        assert_eq!(
            overridden
                .policy
                .creation_control
                .min_successful_requests_between_creation,
            2
        );
        assert_eq!(
            overridden
                .policy
                .creation_control
                .min_creation_interval_secs,
            30
        );

        let inherited = config.cache_policy_for_path("/cc/v1/messages");
        assert_eq!(inherited.namespace, None);
        assert_eq!(
            inherited
                .policy
                .creation_control
                .min_successful_requests_between_creation,
            7
        );
        assert_eq!(
            inherited.policy.creation_control.min_creation_interval_secs,
            120
        );
    }

    #[test]
    fn cache_policy_reported_usage_only_override_does_not_split_cache_scope() {
        let mut config = Config::default();
        config.cache_policy.path_overrides.insert(
            "/reports".to_string(),
            CacheRoutePolicyPatch {
                reported_usage: Some(ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::sample_input_max(64),
                    ..ReportedUsagePathPolicy::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let resolved = config.cache_policy_for_path("/reports/v1/messages");

        assert_eq!(resolved.namespace, None);
        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(resolved.policy.reported_usage.input.max_tokens, 64);
    }

    #[test]
    fn cache_policy_no_cache_route_skips_cache_state_and_is_preserved() {
        let mut config = Config::default();
        config.cache_policy.path_overrides.insert(
            "/plain".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::NoCache),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let normalized = config.cache_policy.normalized();
        assert!(normalized.path_overrides.contains_key("/plain"));

        let resolved = config.cache_policy_for_path("/plain/v1/messages");
        assert_eq!(resolved.namespace, None);
        assert_eq!(resolved.policy.cache_type, PromptCacheStrategyType::NoCache);
        assert!(!resolved.policy.simulation.enabled);
        assert!(!resolved.policy.creation_control.enabled);
        assert!(!resolved.policy.cache_point.enabled);
        assert!(!resolved.policy.reported_usage.enabled);
    }

    #[test]
    fn migration_v16_rewrites_no_cache_routes_to_passthrough() {
        let mut config = Config::default();
        config.runtime_config_migration_version = 15;
        config.cache_policy.path_overrides.insert(
            "/legacy".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::NoCache),
                ..CacheRoutePolicyPatch::default()
            },
        );
        config.cache_policy.default.cache_type = Some(PromptCacheStrategyType::NoCache);
        config.cache_policy.path_overrides.insert(
            "/kept".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                ..CacheRoutePolicyPatch::default()
            },
        );

        assert!(config.apply_runtime_config_migrations());

        assert_eq!(
            config.cache_policy.path_overrides["/legacy"].cache_type,
            Some(PromptCacheStrategyType::Passthrough)
        );
        assert_eq!(
            config.cache_policy.default.cache_type,
            Some(PromptCacheStrategyType::Passthrough)
        );
        assert_eq!(
            config.cache_policy.path_overrides["/kept"].cache_type,
            Some(PromptCacheStrategyType::CurrentHighCache)
        );
        assert_eq!(config.runtime_config_migration_version, 16);
    }

    #[test]
    fn builtin_route_cache_strategy_is_config_driven() {
        let mut config = Config::default();
        config.cache_policy.path_overrides.insert(
            "/cc".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::NoCache),
                ..CacheRoutePolicyPatch::default()
            },
        );
        config.cache_policy.path_overrides.insert(
            "/na".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                route_namespace: Some(false),
                simulation: Some(CacheSimulationPolicyPatch {
                    enabled: Some(true),
                    target_read_ratio: Some(0.72),
                    ..CacheSimulationPolicyPatch::default()
                }),
                reported_usage: Some(ReportedUsagePathPolicy {
                    input: ReportedUsageFieldPolicy::sample_input_max(77),
                    ..ReportedUsagePathPolicy::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );
        config.cache_policy.path_overrides.insert(
            "/ha".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                route_namespace: Some(true),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let cc = config.cache_policy_for_path("/cc/v1/messages");
        assert_eq!(cc.policy.cache_type, PromptCacheStrategyType::NoCache);
        assert_eq!(cc.namespace, None);
        assert!(!cc.policy.reported_usage.enabled);

        let na = config.cache_policy_for_path("/na/v1/messages");
        assert_eq!(
            na.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(na.namespace, None);
        assert!(na.policy.simulation.enabled);
        assert_eq!(na.policy.simulation.target_read_ratio, 0.72);
        assert_eq!(na.policy.reported_usage.input.max_tokens, 77);

        let ha = config.cache_policy_for_path("/ha/v1/messages");
        assert_eq!(
            ha.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(ha.namespace.as_deref(), Some("/ha"));
    }

    #[test]
    fn cache_policy_builtin_defaults_do_not_overwrite_existing_path() {
        let mut cache_policy = CachePolicyConfig::default();
        cache_policy.path_overrides.insert(
            "/cc".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::KiroRsTool),
                ..CacheRoutePolicyPatch::default()
            },
        );

        cache_policy.path_overrides.insert(
            "/na".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                simulation: Some(CacheSimulationPolicyPatch {
                    enabled: Some(true),
                    ..CacheSimulationPolicyPatch::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        let with_builtins = cache_policy.with_builtin_path_defaults();
        for prefix in ["/v1", "/cc", "/ha", "/na"] {
            assert!(with_builtins.path_overrides.contains_key(prefix));
        }
        assert_eq!(
            with_builtins
                .path_overrides
                .get("/cc")
                .and_then(|policy| policy.cache_type),
            Some(PromptCacheStrategyType::KiroRsTool)
        );
        assert_eq!(
            with_builtins
                .path_overrides
                .get("/na")
                .and_then(|policy| policy.cache_type),
            Some(PromptCacheStrategyType::CurrentHighCache)
        );
        assert!(
            with_builtins
                .path_overrides
                .get("/na")
                .and_then(|policy| policy.simulation)
                .is_some()
        );
    }

    #[test]
    fn runtime_config_migration_preserves_explicit_na_policy() {
        let mut config = Config {
            runtime_config_migration_version: CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION,
            ..Config::default()
        };
        config.cache_policy.path_overrides.insert(
            "/na".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::CurrentHighCache),
                reported_usage: Some(ReportedUsagePathPolicy::disabled()),
                cache_point: Some(CachePointPolicyPatch {
                    enabled: Some(true),
                    ..CachePointPolicyPatch::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        assert!(!config.apply_runtime_config_migrations());
        let na = config
            .cache_policy
            .path_overrides
            .get("/na")
            .expect("/na should be retained as an explicit route");
        assert_eq!(
            na.cache_type,
            Some(PromptCacheStrategyType::CurrentHighCache)
        );
        assert!(na.reported_usage.is_some());
        assert!(na.cache_point.is_some());
    }

    #[test]
    fn runtime_config_migration_rewrites_legacy_payload_guard_default_once() {
        let mut config = Config {
            runtime_config_migration_version: 0,
            payload_guard_mode: PayloadGuardMode::Preemptive,
            ..Default::default()
        };

        assert!(config.apply_runtime_config_migrations());
        assert_eq!(config.payload_guard_mode, PayloadGuardMode::OnTooLong);
        assert_eq!(
            config.runtime_config_migration_version,
            CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );

        config.payload_guard_mode = PayloadGuardMode::Preemptive;
        assert!(!config.apply_runtime_config_migrations());
        assert_eq!(config.payload_guard_mode, PayloadGuardMode::Preemptive);
    }

    #[test]
    fn runtime_config_v15_migrates_legacy_auto_sync_without_rewriting_explicit_version() {
        let mut config = Config {
            runtime_config_migration_version: 14,
            kiro_version: "0.11.107".to_string(),
            kiro_version_auto_sync_enabled: true,
            ..Config::default()
        };

        assert!(config.apply_runtime_config_migrations());
        assert_eq!(config.runtime_config_migration_version, 16);
        assert_eq!(config.kiro_version, "0.11.107");
        assert!(config.legacy_auto_sync_migration_pending());

        config.clear_legacy_auto_sync_migration_marker();
        assert!(!config.legacy_auto_sync_migration_pending());
        assert_eq!(config.kiro_version, "0.11.107");
    }

    #[test]
    fn runtime_config_migration_v14_replaces_unedited_task_quality_and_chunked_texts() {
        use crate::model::prompt_injection::{TextKey, catalog};

        let previous_task_quality = catalog::previous_default_texts(TextKey::TaskQuality)[0];
        let previous_chunked = catalog::previous_default_texts(TextKey::ChunkedWritePolicy)[0];
        let mut config = Config {
            runtime_config_migration_version: 13,
            ..Default::default()
        };
        config
            .prompt_injection
            .texts
            .insert(TextKey::TaskQuality, previous_task_quality.to_string());
        config
            .prompt_injection
            .texts
            .insert(TextKey::ChunkedWritePolicy, previous_chunked.to_string());
        config
            .prompt_injection
            .texts
            .insert(TextKey::Custom, "operator text".to_string());

        assert!(config.apply_runtime_config_migrations());
        assert_eq!(
            config.runtime_config_migration_version,
            CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        let injection = &config.prompt_injection;
        assert!(!injection.texts.contains_key(&TextKey::TaskQuality));
        assert!(!injection.texts.contains_key(&TextKey::ChunkedWritePolicy));
        assert_eq!(
            injection.text(TextKey::TaskQuality),
            catalog::DEFAULT_TASK_QUALITY_PROMPT
        );
        assert_eq!(injection.text(TextKey::Custom), "operator text");
        // Route switches are untouched.
        assert_eq!(
            injection.path_overrides,
            PromptInjectionConfig::default().path_overrides
        );

        // Runs once: a later operator choice of the old text is kept.
        config
            .prompt_injection
            .texts
            .insert(TextKey::TaskQuality, previous_task_quality.to_string());
        assert!(!config.apply_runtime_config_migrations());
        assert_eq!(
            config
                .prompt_injection
                .texts
                .get(&TextKey::TaskQuality)
                .map(String::as_str),
            Some(previous_task_quality)
        );
    }

    #[test]
    fn runtime_config_migration_disables_online_usage_rollup_compression_once() {
        let mut config = Config {
            runtime_config_migration_version: 6,
            ..Default::default()
        };
        config.postgres.compress_usage_rollups_on_start = true;

        assert!(config.apply_runtime_config_migrations());
        assert_eq!(
            config.runtime_config_migration_version,
            CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        assert!(!config.postgres.compress_usage_rollups_on_start);

        config.postgres.compress_usage_rollups_on_start = true;
        assert!(!config.apply_runtime_config_migrations());
        assert!(config.postgres.compress_usage_rollups_on_start);
    }

    #[test]
    fn runtime_config_migrations_never_change_the_pool_circuit() {
        for enabled in [false, true] {
            let mut config = Config {
                runtime_config_migration_version: 0,
                external_pools: ExternalPoolsConfig {
                    local_pool_circuit_enabled: enabled,
                    local_pool_circuit_window_secs: 60,
                    local_pool_circuit_open_after_failures: 3,
                    local_pool_circuit_require_distinct_credentials: 2,
                    ..ExternalPoolsConfig::default()
                },
                ..Config::default()
            };
            config.apply_runtime_config_migrations();
            let pools = &config.external_pools;
            assert_eq!(
                pools.local_pool_circuit_enabled, enabled,
                "the switch is left as it is"
            );
            assert_eq!(pools.local_pool_circuit_window_secs, 60);
            assert_eq!(pools.local_pool_circuit_open_after_failures, 3);
            assert_eq!(pools.local_pool_circuit_require_distinct_credentials, 2);
        }
    }

    #[test]
    fn pool_circuit_is_off_by_default() {
        let pools: ExternalPoolsConfig = serde_json::from_str("{}").unwrap();
        assert!(!pools.local_pool_circuit_enabled);
        assert!(!ExternalPoolsConfig::default().local_pool_circuit_enabled);
        assert!(!Config::default().external_pools.local_pool_circuit_enabled);
    }

    #[test]
    fn runtime_config_migration_adds_404_to_external_pool_retry_status_codes_once() {
        let mut config = Config {
            runtime_config_migration_version: 9,
            external_pools: ExternalPoolsConfig {
                external_pool_retry_status_codes: vec![408, 425, 429, 500, 502, 503, 504, 529],
                ..ExternalPoolsConfig::default()
            },
            ..Config::default()
        };

        assert!(config.apply_runtime_config_migrations());
        assert_eq!(
            config.runtime_config_migration_version,
            CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        assert_eq!(
            config.external_pools.external_pool_retry_status_codes,
            vec![404, 408, 425, 429, 500, 502, 503, 504, 529]
        );

        config.external_pools.external_pool_retry_status_codes =
            vec![404, 408, 425, 429, 500, 502, 503, 504, 529];
        assert!(!config.apply_runtime_config_migrations());
    }

    #[test]
    fn runtime_config_migration_restores_legacy_scheduler_fallback_intent_once() {
        for legacy_version in [0, 1, 2, 3, 4] {
            let mut config = Config {
                runtime_config_migration_version: legacy_version,
                ..Default::default()
            };
            config.external_pools.external_pools_enabled = true;
            config.external_pools.fallback_on_scheduler_redis_degraded = false;

            assert!(config.apply_runtime_config_migrations());
            assert_eq!(
                config.runtime_config_migration_version,
                CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
            );
            assert!(
                config.external_pools.fallback_on_scheduler_redis_degraded,
                "legacy migration version {legacy_version} must retain broad local fallback intent"
            );

            config.external_pools.fallback_on_scheduler_redis_degraded = false;
            assert!(!config.apply_runtime_config_migrations());
            assert!(
                !config.external_pools.fallback_on_scheduler_redis_degraded,
                "an explicit post-migration opt-out must be stable"
            );
        }
    }

    #[test]
    fn runtime_config_migration_does_not_enable_scheduler_fallback_without_legacy_intent() {
        let mut external_disabled = Config {
            runtime_config_migration_version: 4,
            ..Default::default()
        };
        external_disabled.external_pools.external_pools_enabled = false;
        external_disabled
            .external_pools
            .fallback_on_scheduler_redis_degraded = false;
        assert!(external_disabled.apply_runtime_config_migrations());
        assert!(
            !external_disabled
                .external_pools
                .fallback_on_scheduler_redis_degraded
        );

        for disable_legacy_fallback in ["capacity", "no_credentials", "transient"] {
            let mut config = Config {
                runtime_config_migration_version: 4,
                ..Default::default()
            };
            config.external_pools.external_pools_enabled = true;
            config.external_pools.fallback_on_scheduler_redis_degraded = false;
            match disable_legacy_fallback {
                "capacity" => config.external_pools.fallback_on_local_capacity_exhausted = false,
                "no_credentials" => {
                    config.external_pools.fallback_on_no_available_credentials = false
                }
                "transient" => config.external_pools.fallback_on_local_transient_exhausted = false,
                _ => unreachable!(),
            }

            assert!(config.apply_runtime_config_migrations());
            assert!(
                !config.external_pools.fallback_on_scheduler_redis_degraded,
                "partial legacy fallback policy {disable_legacy_fallback} must not be broadened"
            );
        }

        let mut explicit_true = Config {
            runtime_config_migration_version: 4,
            ..Default::default()
        };
        explicit_true.external_pools.external_pools_enabled = true;
        assert!(explicit_true.apply_runtime_config_migrations());
        assert!(
            explicit_true
                .external_pools
                .fallback_on_scheduler_redis_degraded
        );
    }

    #[test]
    fn runtime_config_migration_bounds_legacy_unlimited_external_wait() {
        let mut config = Config {
            runtime_config_migration_version: 4,
            ..Default::default()
        };
        config.external_pools.external_pool_capacity_mode = ExternalPoolCapacityMode::Wait;
        config.external_pools.external_pool_dispatch_max_wait_secs = 0;

        assert!(config.apply_runtime_config_migrations());
        assert_eq!(
            config.external_pools.external_pool_dispatch_max_wait_secs,
            default_external_pool_dispatch_max_wait_secs()
        );
        assert_eq!(config.external_pools.effective_dispatch_max_wait_secs(), 5);
    }

    #[test]
    fn default_task_quality_prompt_does_not_prime_internal_transcript_fingerprints() {
        for marker in [
            "readHash",
            "editHash",
            "bashHash",
            "Tool results:",
            "Tool results provided",
            "function_results",
        ] {
            assert!(
                !crate::model::prompt_injection::catalog::DEFAULT_TASK_QUALITY_PROMPT
                    .contains(marker),
                "default prompt must not teach the model internal marker {marker}"
            );
        }
    }

    #[test]
    fn cache_policy_legacy_defined_cache_routes_default_to_current_strategy() {
        let config = Config {
            defined_cache_routes: vec!["/dfcache/team-a".to_string()],
            ..Default::default()
        };

        let resolved = config.cache_policy_for_path("/dfcache/team-a/v1/messages");

        assert_eq!(
            resolved.policy.cache_type,
            PromptCacheStrategyType::CurrentHighCache
        );
        assert_eq!(resolved.namespace.as_deref(), Some("/dfcache/team-a"));
    }

    #[test]
    fn cache_policy_validation_rejects_invalid_path_values() {
        let mut config = Config::default();
        config.cache_policy.path_overrides.insert(
            "/bad".to_string(),
            CacheRoutePolicyPatch {
                simulation: Some(CacheSimulationPolicyPatch {
                    target_read_ratio: Some(1.5),
                    ..CacheSimulationPolicyPatch::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );

        assert!(
            config
                .cache_policy
                .validate(config.legacy_cache_route_policy_default())
                .is_err()
        );

        let mut invalid_prefix = Config::default();
        invalid_prefix
            .cache_policy
            .path_overrides
            .insert(" ".to_string(), CacheRoutePolicyPatch::default());
        assert!(
            invalid_prefix
                .cache_policy
                .validate(invalid_prefix.legacy_cache_route_policy_default())
                .is_err()
        );

        let mut invalid_creation_control = Config::default();
        invalid_creation_control.cache_policy.path_overrides.insert(
            "/bad-creation".to_string(),
            CacheRoutePolicyPatch {
                creation_control: Some(PromptCacheCreationControlConfig {
                    min_creation_delta_tokens: -1,
                    ..PromptCacheCreationControlConfig::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );
        assert!(
            invalid_creation_control
                .cache_policy
                .validate(invalid_creation_control.legacy_cache_route_policy_default())
                .is_err()
        );

        let mut invalid_bounds = Config::default();
        invalid_bounds.cache_policy.path_overrides.insert(
            "/bad-bounds".to_string(),
            CacheRoutePolicyPatch {
                bounds: Some(CacheBoundsPolicyPatch {
                    entry_ttl_secs: Some(0),
                    ..CacheBoundsPolicyPatch::default()
                }),
                ..CacheRoutePolicyPatch::default()
            },
        );
        assert!(
            invalid_bounds
                .cache_policy
                .validate(invalid_bounds.legacy_cache_route_policy_default())
                .is_err()
        );

        let mut invalid_stable_segment = Config::default();
        invalid_stable_segment.cache_policy.path_overrides.insert(
            "/bad-stable".to_string(),
            CacheRoutePolicyPatch {
                cache_type: Some(PromptCacheStrategyType::StableSegmentCache),
                stable_segment: Some(Box::new(StableSegmentCachePolicyPatch {
                    coverage_ratio: Some(1.5),
                    default_ttl_secs: Some(300),
                    extended_ttl_secs: Some(60),
                    ..StableSegmentCachePolicyPatch::default()
                })),
                ..CacheRoutePolicyPatch::default()
            },
        );
        assert!(
            invalid_stable_segment
                .cache_policy
                .validate(invalid_stable_segment.legacy_cache_route_policy_default())
                .is_err()
        );
    }

    #[test]
    fn config_example_load_keeps_prompt_injection_and_route_features() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let example_path = std::path::Path::new(manifest_dir).join("config.example.json");
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&example_path).unwrap()).unwrap();
        let expected_injection: super::super::prompt_injection::PromptInjectionConfig =
            serde_json::from_value(raw["promptInjection"].clone()).unwrap();
        let expected_route_features: super::super::prompt_injection::RouteFeaturesConfig =
            serde_json::from_value(raw["routeFeatures"].clone()).unwrap();

        // Real load path, including legacy prompt field migration.
        let config = Config::load(&example_path).unwrap();
        assert_eq!(config.prompt_injection, expected_injection);
        assert_eq!(config.route_features, expected_route_features);
        assert_eq!(
            config.claude_models_only,
            raw["claudeModelsOnly"].as_bool().unwrap()
        );

        // Migration-only fields would make the loader rebuild both sections from legacy
        // defaults and silently discard what the example file says.
        let mut parsed: Config = serde_json::from_value(raw).unwrap();
        assert!(
            !parsed.migrate_legacy_prompt_fields(),
            "config.example.json must not carry migration-only legacy fields"
        );
    }

    #[test]
    fn config_example_bootstraps_desired_reported_usage_defaults() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let example_path = std::path::Path::new(manifest_dir).join("config.example.json");
        let json = std::fs::read_to_string(example_path).unwrap();
        let config: Config = serde_json::from_str(&json).unwrap();

        assert_eq!(config.payload_guard_mode, PayloadGuardMode::OnTooLong);
        assert_eq!(config.inference_upstream_max_attempts, 4);
        assert_eq!(config.auxiliary_upstream_max_attempts, 2);
        assert_eq!(
            config.auxiliary_upstream_max_concurrent_requests,
            DEFAULT_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS
        );
        assert_eq!(config.token_refresh_max_rpm, DEFAULT_TOKEN_REFRESH_MAX_RPM);
        assert_eq!(config.token_refresh_burst, DEFAULT_TOKEN_REFRESH_BURST);
        assert_eq!(
            config.token_refresh_background_enabled,
            DEFAULT_TOKEN_REFRESH_BACKGROUND_ENABLED
        );
        assert_eq!(
            config.token_refresh_background_interval_secs,
            DEFAULT_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS
        );
        assert_eq!(
            config.token_refresh_background_lead_secs,
            DEFAULT_TOKEN_REFRESH_BACKGROUND_LEAD_SECS
        );
        assert_eq!(
            config.inventory_renew_min_interval_secs,
            DEFAULT_INVENTORY_RENEW_MIN_INTERVAL_SECS
        );
        assert_eq!(
            config.inventory_renew_max_per_pass,
            DEFAULT_INVENTORY_RENEW_MAX_PER_PASS
        );
        assert!(!config.weighted_capacity.enabled);
        assert_eq!(config.weighted_capacity.max_units_per_request, 8);
        assert_eq!(config.weighted_capacity.units_for_tokens(1_000_000), 1);

        let default_policy = config.reported_usage.policy_for_path("/v1/messages");
        assert_eq!(default_policy.input.mode, ReportedUsageFieldMode::Raw);
        assert_eq!(default_policy.output.mode, ReportedUsageFieldMode::Raw);
        assert_eq!(default_policy.final_cache_read_max_tokens, 700_000);
        assert_eq!(default_policy.final_cache_read_jitter_min_tokens, 0);
        assert_eq!(default_policy.final_cache_read_jitter_max_tokens, 0);
        assert_eq!(default_policy.final_cache_creation_max_tokens, 400_000);
        assert_eq!(
            default_policy.final_cache_creation_jitter_min_tokens,
            20_000
        );
        assert_eq!(
            default_policy.final_cache_creation_jitter_max_tokens,
            45_000
        );
        assert!(default_policy.final_output_guard_enabled);
        assert_eq!(default_policy.output_uplift_min_tokens, 1_000);
        assert_eq!(default_policy.output_uplift_percent, 50);
        assert_eq!(default_policy.final_output_max_tokens, 200_000);
        assert_eq!(default_policy.final_output_jitter_min_tokens, 5_000);
        assert_eq!(default_policy.final_output_jitter_max_tokens, 12_000);
        assert_eq!(
            default_policy.cache_read.mode,
            ReportedUsageFieldMode::Preserve
        );
        assert_eq!(
            default_policy.cache_creation.mode,
            ReportedUsageFieldMode::Preserve
        );

        let cc_policy = config.reported_usage.policy_for_path("/cc/v1/messages");
        assert_eq!(cc_policy.final_cache_read_max_tokens, 700_000);
        assert_eq!(cc_policy.final_cache_creation_max_tokens, 400_000);
        assert_eq!(cc_policy.final_cache_creation_jitter_min_tokens, 20_000);
        assert_eq!(cc_policy.final_cache_creation_jitter_max_tokens, 45_000);
        assert!(cc_policy.final_output_guard_enabled);
        assert_eq!(cc_policy.output_uplift_min_tokens, 1_000);
        assert_eq!(cc_policy.output_uplift_percent, 50);
        assert_eq!(cc_policy.final_output_max_tokens, 200_000);
        assert_eq!(cc_policy.final_output_jitter_min_tokens, 5_000);
        assert_eq!(cc_policy.final_output_jitter_max_tokens, 12_000);
        assert_eq!(cc_policy.input.mode, ReportedUsageFieldMode::SampleMax);
        assert_eq!(cc_policy.input.max_tokens, 96);
        assert!(cc_policy.input.move_delta_to_cache_read);
        assert_eq!(
            cc_policy.cache_creation.mode,
            ReportedUsageFieldMode::SampleTarget
        );
        assert_eq!(cc_policy.cache_creation.target_tokens, 3_000);
        assert_eq!(cc_policy.cache_creation.normal_max_multiplier, 1.2);

        let ha_policy = config.reported_usage.policy_for_path("/ha/v1/messages");
        assert!(ha_policy.final_output_guard_enabled);
        assert_eq!(ha_policy.output_uplift_min_tokens, 1_000);
        assert_eq!(ha_policy.output_uplift_percent, 50);
        assert_eq!(ha_policy.final_output_max_tokens, 200_000);
        assert_eq!(ha_policy.final_output_jitter_min_tokens, 5_000);
        assert_eq!(ha_policy.final_output_jitter_max_tokens, 12_000);
        assert_eq!(ha_policy.input.mode, ReportedUsageFieldMode::SampleMax);
        assert_eq!(
            ha_policy.cache_creation.mode,
            ReportedUsageFieldMode::Preserve
        );

        assert!(!config.reported_usage.path_overrides.contains_key("/na"));
        assert!(
            config
                .reported_usage
                .policy_for_path("/na/v1/messages")
                .enabled
        );
    }

    #[test]
    fn inference_attempt_budget_uses_compatible_default_and_preserves_explicit_value() {
        let historical: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(historical.inference_upstream_max_attempts, 4);

        let explicit: Config =
            serde_json::from_str(r#"{"inferenceUpstreamMaxAttempts":7}"#).unwrap();
        assert_eq!(explicit.inference_upstream_max_attempts, 7);
    }

    #[test]
    fn auxiliary_focus_limits_default_round_trip_and_ignore_prompt_steering_for_five_rounds() {
        for _ in 0..5 {
            let historical: Config = serde_json::from_str("{}").unwrap();
            assert_eq!(historical.auxiliary_upstream_max_attempts, 2);
            assert_eq!(
                historical.auxiliary_upstream_max_concurrent_requests,
                DEFAULT_AUXILIARY_UPSTREAM_MAX_CONCURRENT_REQUESTS
            );
            assert_eq!(
                historical.token_refresh_max_rpm,
                DEFAULT_TOKEN_REFRESH_MAX_RPM
            );
            assert_eq!(historical.token_refresh_burst, DEFAULT_TOKEN_REFRESH_BURST);
            assert!(historical.token_refresh_background_enabled);
            assert_eq!(
                historical.token_refresh_background_interval_secs,
                DEFAULT_TOKEN_REFRESH_BACKGROUND_INTERVAL_SECS
            );
            assert_eq!(
                historical.token_refresh_background_lead_secs,
                DEFAULT_TOKEN_REFRESH_BACKGROUND_LEAD_SECS
            );

            let explicit: Config = serde_json::from_str(
                r#"{
                    "auxiliaryUpstreamMaxAttempts": 7,
                    "auxiliaryUpstreamMaxConcurrentRequests": 31,
                    "tokenRefreshMaxRpm": 120,
                    "tokenRefreshBurst": 16,
                    "tokenRefreshBackgroundEnabled": false,
                    "tokenRefreshBackgroundIntervalSecs": 120,
                    "tokenRefreshBackgroundLeadSecs": 900,
                    "claudeModelsOnly": true
                }"#,
            )
            .unwrap();
            assert_eq!(explicit.auxiliary_upstream_max_attempts, 7);
            assert_eq!(explicit.auxiliary_upstream_max_concurrent_requests, 31);
            assert_eq!(explicit.token_refresh_max_rpm, 120);
            assert_eq!(explicit.token_refresh_burst, 16);
            assert!(!explicit.token_refresh_background_enabled);
            assert_eq!(explicit.token_refresh_background_interval_secs, 120);
            assert_eq!(explicit.token_refresh_background_lead_secs, 900);
            assert!(explicit.claude_models_only);

            let round_trip: Config =
                serde_json::from_value(serde_json::to_value(&explicit).unwrap()).unwrap();
            assert_eq!(round_trip.auxiliary_upstream_max_attempts, 7);
            assert_eq!(round_trip.auxiliary_upstream_max_concurrent_requests, 31);
            assert_eq!(round_trip.token_refresh_max_rpm, 120);
            assert_eq!(round_trip.token_refresh_burst, 16);
            assert!(!round_trip.token_refresh_background_enabled);
            assert_eq!(round_trip.token_refresh_background_interval_secs, 120);
            assert_eq!(round_trip.token_refresh_background_lead_secs, 900);
            assert!(round_trip.claude_models_only);
        }
    }
}
