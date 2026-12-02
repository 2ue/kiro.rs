#[allow(unused_imports)]
use super::*;

/// 上游 payload shaping 配置。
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
    /// GIF 不处理，失败时保留原图。只在本地多模态预处理阶段执行：直接转发给账号的请求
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

pub(crate) fn default_image_resize_max_long_side() -> u32 {
    1568
}

pub(crate) fn default_image_resize_max_bytes() -> usize {
    400_000
}

pub(crate) fn default_image_resize_jpeg_quality() -> u8 {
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

/// 请求参数兼容开关（`localRequestCompat`）。
///
/// 每一项对应一种「客户端发了严格校验不收的写法时怎么处理」的行为：开着就改写后继续，
/// 关掉就交给严格校验（多数情况下返回 400）。已有的兼容行为默认开启，零配置时与之前完全
/// 一致；新增的兼容默认也开启，因为它们只把原本会被拒绝或计费的请求改成可用。
///
/// 改写发生在请求入口、选路之前，本地账号和账号都会收到改写后的请求体；账号的
/// 参数透传方式不受这里影响。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalRequestCompatConfig {
    /// `output_config.effort: "none"`（不区分大小写、忽略首尾空白）视为未指定并删除。已有行为。
    pub drop_effort_none: bool,
    /// `thinking.type: "between_tools"` 改为 `adaptive`。已有行为。
    pub thinking_type_aliases: bool,
    /// thinking 预算与 max_tokens 不匹配时自动修复（预算过小抬到 1024、超出时扩大 max_tokens
    /// 或收紧预算、adaptive/disabled 去掉 budget）。已有行为。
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
/// the 上游 upstream. `anthropic-strict` minimizes synthetic protocol and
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
        Self::Off
    }
}

/// 上游 payload guard 的大小裁剪触发模式。
///
/// `preemptive` 在 上游 local path 按 `payloadGuardMaxWeight`、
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadGuardConfig {
    pub enabled: bool,
    pub max_bytes: usize,
    pub trim_history: bool,
    pub shaping: PayloadShapingConfig,
}
