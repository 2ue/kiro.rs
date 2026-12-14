//! WebSearch 工具处理模块
//!
//! 实现 Anthropic WebSearch 请求到 Kiro MCP 的转换和响应生成

use std::{convert::Infallible, sync::Arc};

use axum::{body::Body, http::StatusCode, response::Response};
use bytes::Bytes;
use futures::{Stream, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::envelope;
use super::inference_attempt_budget::InferenceAttemptBudget;
use super::stream::SseEvent;
use super::types::MessagesRequest;
use crate::http_client::{HttpSendError, response_bytes_with_limit_and_body_timeout};
use crate::kiro::call_trace::McpCallAttributionSink;
use crate::kiro::provider::{McpCallAttribution, McpCallFailureKind};

const MAX_MCP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const WEB_SEARCH_QUERY_PREFIX: &str = "Perform a web search for the query:";
const KNOWN_NATIVE_WEB_SEARCH_TOOL_TYPES: &[&str] = &[
    "web_search_20250305",
    "web_search_20260209",
    "web_search_20260318",
];

/// MCP 请求
#[derive(Debug, Serialize)]
pub struct McpRequest {
    pub id: String,
    pub jsonrpc: String,
    pub method: String,
    pub params: McpParams,
}

/// MCP 请求参数
#[derive(Debug, Serialize)]
pub struct McpParams {
    pub name: String,
    pub arguments: McpArguments,
}

/// MCP 参数
#[derive(Debug, Serialize)]
pub struct McpArguments {
    pub query: String,
}

/// MCP 响应
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct McpResponse {
    pub error: Option<Value>,
    pub id: String,
    pub jsonrpc: String,
    pub result: Option<McpResult>,
}

/// MCP 结果
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct McpResult {
    pub content: Vec<McpContent>,
    #[serde(rename = "isError")]
    pub is_error: bool,
}

/// MCP 内容
#[derive(Debug, Deserialize)]
pub struct McpContent {
    #[serde(rename = "type")]
    pub content_type: String,
    pub text: String,
}

/// WebSearch 搜索结果
#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct WebSearchResults {
    pub results: Vec<WebSearchResult>,
    #[serde(rename = "totalResults")]
    pub total_results: Option<i32>,
    pub query: Option<String>,
    pub error: Option<String>,
}

/// 单个搜索结果
#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: Option<String>,
    /// Opaque Anthropic field when the search provider supplies one.
    ///
    /// Kiro MCP currently returns snippets instead, so the compatibility fallback remains the
    /// snippet. When an upstream provider starts returning the official opaque value, preserve it
    /// byte-for-byte instead of silently replacing it.
    #[serde(rename = "encrypted_content")]
    pub encrypted_content: Option<String>,
    /// Opaque citation reference supplied by a search provider, if available.
    #[serde(rename = "encrypted_index")]
    pub encrypted_index: Option<String>,
    #[serde(rename = "publishedDate")]
    pub published_date: Option<i64>,
    pub id: Option<String>,
    pub domain: Option<String>,
    #[serde(rename = "maxVerbatimWordLimit")]
    pub max_verbatim_word_limit: Option<i32>,
    #[serde(rename = "publicDomain")]
    pub public_domain: Option<bool>,
}

pub enum WebSearchOutcome {
    Control(super::pool_screening::PoolScreeningControl),
    Success {
        response: Response,
        /// 原始（整形前）input tokens；模型驱动模式下是所有模型调用的累加值。
        raw_input_tokens: i32,
        output_tokens: i32,
        /// 下发给客户端的最终 usage（经过 `usage_mapper`）。
        reported_usage: super::cache::CacheUsage,
        attribution: McpCallAttribution,
        /// 成功执行的搜索次数（用量记录诊断用）。
        web_search_requests: u32,
    },
    /// 模型驱动模式的流式响应：首轮模型调用成功后立即开始下发，后续轮次边执行边写入。
    /// 结果在流结束前写入 `completion`，由 handler 在流结束时记录用量。
    StreamingSuccess {
        response: Response,
        completion: WebSearchStreamCompletionSlot,
        /// 首轮模型调用的归因；客户端在流结束前断开时用于记录。
        attribution: McpCallAttribution,
    },
    Failure {
        response: Response,
        error_type: &'static str,
        internal_reason: &'static str,
        attribution: McpCallAttribution,
        tool_error: Option<WebSearchToolErrorOutcome>,
    },
}

pub struct WebSearchToolErrorOutcome {
    pub response: Response,
    pub output_tokens: i32,
    /// 下发给客户端的最终 usage（经过 `usage_mapper`）。
    pub reported_usage: super::cache::CacheUsage,
    pub error_code: &'static str,
    pub internal_reason: &'static str,
}

/// 下游 usage 改写：输入原始 usage（input 为请求估算、output 为摘要估算、无缓存），
/// 返回最终下发的 usage。message_start、message_delta 和非流式响应体使用同一个结果。
pub type WebSearchUsageMapper<'a> =
    &'a (dyn Fn(super::cache::CacheUsage) -> super::cache::CacheUsage + Send + Sync);

/// 可跨任务持有的 usage 改写（模型驱动流式模式在后台任务里计算最终 usage）。
pub type SharedWebSearchUsageMapper =
    Arc<dyn Fn(super::cache::CacheUsage) -> super::cache::CacheUsage + Send + Sync>;

/// 模型驱动流式响应的最终结果，后台任务在发送最后的事件之前写入。
#[derive(Debug, Clone)]
pub struct WebSearchStreamCompletion {
    pub raw_input_tokens: i32,
    pub output_tokens: i32,
    pub reported_usage: super::cache::CacheUsage,
    pub attribution: McpCallAttribution,
    pub web_search_requests: u32,
    pub stop_reason: &'static str,
    /// 响应已开始后某一轮模型调用失败：(error_type, internal_reason)。
    pub failure: Option<(&'static str, &'static str)>,
}

pub type WebSearchStreamCompletionSlot = Arc<parking_lot::Mutex<Option<WebSearchStreamCompletion>>>;

pub struct WebSearchRequestContext<'a> {
    pub provider: Arc<crate::kiro::provider::KiroProvider>,
    pub payload: &'a MessagesRequest,
    /// 响应里报告的模型（客户端请求的模型）。
    pub display_model: &'a str,
    pub input_tokens: i32,
    /// 路由需要整形 websearch usage 时提供；None 时按原始估算下发（原有行为）。
    pub usage_mapper: Option<WebSearchUsageMapper<'a>>,
    pub inference_attempt_budget: Arc<InferenceAttemptBudget>,
    pub attribution_sink: Arc<McpCallAttributionSink>,
    pub request_id: &'a str,
    pub error_id: &'a str,
}

struct WebSearchResponseContext<'a> {
    model: &'a str,
    query: &'a str,
    tool_use_id: &'a str,
    summary: &'a str,
    /// 最终下发的 usage；message_start 只取其中的 input / 缓存字段，output 为 0。
    usage: super::cache::CacheUsage,
    /// 成功执行的搜索次数，写入最终 usage 的 `server_tool_use.web_search_requests`。
    web_search_requests: u32,
}

impl WebSearchResponseContext<'_> {
    fn start_usage_json(&self) -> Value {
        usage_json(self.usage, 0, None)
    }

    fn final_usage_json(&self) -> Value {
        usage_json(
            self.usage,
            self.usage.output_tokens,
            Some(self.web_search_requests),
        )
    }
}

/// Anthropic usage object for WebSearch responses.
///
/// `server_tool_use` is appended after usage shaping and only on the final usage
/// (`message_delta` / non-streaming body): it is a protocol counter, not a token field, and
/// downstream billing parses only the four standard token fields.
pub(crate) fn usage_json(
    usage: super::cache::CacheUsage,
    output_tokens: i32,
    web_search_requests: Option<u32>,
) -> Value {
    let mut value = json!({
        "input_tokens": usage.input_tokens.max(0),
        "cache_creation_input_tokens": usage.cache_creation_input_tokens.max(0),
        "cache_read_input_tokens": usage.cache_read_input_tokens.max(0),
        "cache_creation": usage
            .cache_creation_breakdown_json()
            .unwrap_or_else(|| json!({
                "ephemeral_5m_input_tokens": 0,
                "ephemeral_1h_input_tokens": 0
            })),
        "output_tokens": output_tokens.max(0),
        "output_tokens_details": {"thinking_tokens": 0},
        "service_tier": "standard",
        "inference_geo": "global",
        "speed": "standard"
    });
    if let Some(requests) = web_search_requests {
        // Both counters are always present on a served usage; a search-only turn reports no fetches.
        value["server_tool_use"] = json!({
            "web_search_requests": requests,
            "web_fetch_requests": 0
        });
    }
    value
}

/// websearch 的原始 usage：input 为请求估算，output 为摘要估算，没有缓存字段。
pub(crate) fn raw_websearch_usage(
    input_tokens: i32,
    output_tokens: i32,
) -> super::cache::CacheUsage {
    super::cache::CacheUsage {
        total_input_tokens: input_tokens.max(0),
        input_tokens: input_tokens.max(0),
        output_tokens: output_tokens.max(0),
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

fn map_websearch_usage(
    mapper: Option<WebSearchUsageMapper<'_>>,
    input_tokens: i32,
    output_tokens: i32,
) -> super::cache::CacheUsage {
    let raw = raw_websearch_usage(input_tokens, output_tokens);
    mapper.map(|mapper| mapper(raw)).unwrap_or(raw)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebSearchFailureKind {
    Scheduler,
    InvalidRequest,
    RateLimit,
    Timeout,
    AttemptLimit,
    Upstream,
    Protocol,
}

#[derive(Debug, Clone)]
struct WebSearchFailure {
    kind: WebSearchFailureKind,
    internal_reason: &'static str,
    attribution: Box<McpCallAttribution>,
    control: Option<Box<super::pool_screening::PoolScreeningControl>>,
}

impl WebSearchFailure {
    fn new(kind: WebSearchFailureKind, internal_reason: &'static str) -> Self {
        Self {
            kind,
            internal_reason,
            attribution: Box::default(),
            control: None,
        }
    }

    fn with_attribution(mut self, attribution: McpCallAttribution) -> Self {
        self.attribution = Box::new(attribution);
        self
    }

    fn from_provider_error(error: &anyhow::Error) -> Self {
        if let Some(control) = super::pool_screening::PoolScreeningControl::from_error(error) {
            let mut failure = Self::new(WebSearchFailureKind::Upstream, "pool_screening_control");
            failure.control = Some(Box::new(control));
            return failure;
        }
        let failure = match crate::kiro::provider::KiroProvider::mcp_failure_kind_from_error(error)
        {
            Some(McpCallFailureKind::Scheduler) => Self::new(
                WebSearchFailureKind::Scheduler,
                "websearch_mcp_scheduler_unavailable",
            ),
            Some(McpCallFailureKind::InvalidRequest) => Self::new(
                WebSearchFailureKind::InvalidRequest,
                "websearch_mcp_invalid_request",
            ),
            Some(McpCallFailureKind::RateLimit) => {
                Self::new(WebSearchFailureKind::RateLimit, "websearch_mcp_rate_limit")
            }
            Some(McpCallFailureKind::Timeout) => {
                Self::new(WebSearchFailureKind::Timeout, "websearch_mcp_timeout")
            }
            Some(McpCallFailureKind::ResponseTooLarge) => Self::new(
                WebSearchFailureKind::Protocol,
                "websearch_mcp_response_too_large",
            ),
            Some(McpCallFailureKind::BodyRead) => {
                Self::new(WebSearchFailureKind::Upstream, "websearch_mcp_body_read")
            }
            Some(McpCallFailureKind::Protocol) => Self::new(
                WebSearchFailureKind::Protocol,
                "websearch_mcp_protocol_error",
            ),
            Some(McpCallFailureKind::AttemptLimit) => Self::new(
                WebSearchFailureKind::AttemptLimit,
                "websearch_mcp_attempt_limit",
            ),
            Some(McpCallFailureKind::AuxiliaryAttemptLimit) => Self::new(
                WebSearchFailureKind::AttemptLimit,
                "websearch_auxiliary_attempt_limit",
            ),
            Some(McpCallFailureKind::AuxiliaryConcurrency) => Self::new(
                WebSearchFailureKind::AttemptLimit,
                "websearch_auxiliary_concurrency",
            ),
            Some(McpCallFailureKind::Upstream) | None => Self::new(
                WebSearchFailureKind::Upstream,
                "websearch_mcp_upstream_error",
            ),
        };
        failure.with_attribution(
            crate::kiro::provider::KiroProvider::mcp_attribution_from_error(error),
        )
    }

    fn into_outcome(self, request_id: &str, error_id: &str) -> WebSearchOutcome {
        self.into_outcome_with_tool_error(request_id, error_id, None)
    }

    fn into_outcome_with_tool_error(
        self,
        request_id: &str,
        error_id: &str,
        tool_error: Option<WebSearchToolErrorOutcome>,
    ) -> WebSearchOutcome {
        if let Some(control) = self.control {
            return WebSearchOutcome::Control(*control);
        }
        let (status, error_type, message, retry_after) = match self.kind {
            WebSearchFailureKind::Scheduler => (
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                Some("1".to_string()),
            ),
            WebSearchFailureKind::InvalidRequest => (
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                envelope::PUBLIC_INVALID_REQUEST_MESSAGE,
                None,
            ),
            WebSearchFailureKind::RateLimit => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                envelope::PUBLIC_RATE_LIMIT_MESSAGE,
                Some("1".to_string()),
            ),
            WebSearchFailureKind::Timeout => (
                StatusCode::GATEWAY_TIMEOUT,
                "api_error",
                envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                None,
            ),
            WebSearchFailureKind::AttemptLimit => (
                StatusCode::SERVICE_UNAVAILABLE,
                "api_error",
                envelope::PUBLIC_TEMPORARY_FAILURE_MESSAGE,
                Some("1".to_string()),
            ),
            WebSearchFailureKind::Upstream | WebSearchFailureKind::Protocol => (
                StatusCode::BAD_GATEWAY,
                "api_error",
                envelope::PUBLIC_PROCESSING_FAILED_MESSAGE,
                None,
            ),
        };
        let public_message = envelope::public_message_with_error_id(message, error_id);
        let mut headers = vec![("x-error-id", error_id.to_string())];
        if let Some(retry_after) = retry_after {
            headers.push(("retry-after", retry_after));
        }
        WebSearchOutcome::Failure {
            response: envelope::error_response_with_id_and_headers(
                status,
                error_type,
                public_message,
                request_id,
                headers,
            ),
            error_type,
            internal_reason: self.internal_reason,
            attribution: *self.attribution,
            tool_error,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum WebSearchToolErrorCode {
    TooManyRequests,
    InvalidToolInput,
    MaxUsesExceeded,
    QueryTooLong,
    RequestTooLarge,
    Unavailable,
}

impl WebSearchToolErrorCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::TooManyRequests => "too_many_requests",
            Self::InvalidToolInput => "invalid_tool_input",
            Self::MaxUsesExceeded => "max_uses_exceeded",
            Self::QueryTooLong => "query_too_long",
            Self::RequestTooLarge => "request_too_large",
            Self::Unavailable => "unavailable",
        }
    }
}

fn websearch_tool_error_code_for_failure(failure: &WebSearchFailure) -> WebSearchToolErrorCode {
    match failure.kind {
        WebSearchFailureKind::InvalidRequest => WebSearchToolErrorCode::InvalidToolInput,
        WebSearchFailureKind::RateLimit => WebSearchToolErrorCode::TooManyRequests,
        WebSearchFailureKind::Scheduler
        | WebSearchFailureKind::Timeout
        | WebSearchFailureKind::AttemptLimit
        | WebSearchFailureKind::Upstream
        | WebSearchFailureKind::Protocol => WebSearchToolErrorCode::Unavailable,
    }
}

fn should_continue_after_websearch_failure(failure: &WebSearchFailure) -> bool {
    !matches!(
        failure.internal_reason,
        "websearch_mcp_malformed_json"
            | "websearch_mcp_invalid_envelope"
            | "websearch_mcp_missing_result"
            | "websearch_mcp_non_utf8_response"
            | "websearch_mcp_response_too_large"
            | "websearch_mcp_invalid_search_result"
            | "websearch_mcp_protocol_error"
    )
}

fn is_known_native_web_search_tool_type(tool_type: &str) -> bool {
    KNOWN_NATIVE_WEB_SEARCH_TOOL_TYPES.contains(&tool_type)
}

fn is_versioned_web_search_tool_type(tool_type: &str) -> bool {
    let Some(version) = tool_type.strip_prefix("web_search_") else {
        return false;
    };
    version.len() == 8 && version.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_native_web_search_tool(tool: &crate::anthropic::types::Tool) -> bool {
    tool.name == "web_search"
        && tool
            .tool_type
            .as_deref()
            .is_some_and(is_versioned_web_search_tool_type)
}

pub fn has_unlisted_native_web_search_tool_type(req: &MessagesRequest) -> bool {
    req.tools.as_ref().is_some_and(|tools| {
        tools
            .iter()
            .filter(|tool| tool.name == "web_search")
            .filter_map(|tool| tool.tool_type.as_deref())
            .any(|tool_type| {
                is_versioned_web_search_tool_type(tool_type)
                    && !is_known_native_web_search_tool_type(tool_type)
            })
    })
}

pub fn has_misnamed_native_web_search_tool(req: &MessagesRequest) -> bool {
    req.tools.as_ref().is_some_and(|tools| {
        tools.iter().any(|tool| {
            tool.name != "web_search"
                && tool
                    .tool_type
                    .as_deref()
                    .is_some_and(is_versioned_web_search_tool_type)
        })
    })
}

/// 检查请求是否声明了 Anthropic 原生 WebSearch 工具。
pub fn has_native_web_search_tool(req: &MessagesRequest) -> bool {
    req.tools
        .as_ref()
        .is_some_and(|tools| tools.iter().any(is_native_web_search_tool))
}

/// 当前用户轮没有可用的搜索文本时（例如只有工具结果或图片），移除原生 WebSearch 工具，
/// 让请求按普通对话处理，而不是直接报错或复用历史里的旧 query。返回移除的工具数。
pub fn strip_native_web_search_tools_without_query(req: &mut MessagesRequest) -> usize {
    if !has_native_web_search_tool(req) || extract_search_query(req).is_some() {
        return 0;
    }
    let Some(tools) = req.tools.as_mut() else {
        return 0;
    };
    let before = tools.len();
    tools.retain(|tool| !is_native_web_search_tool(tool));
    let removed = before - tools.len();
    if tools.is_empty() {
        req.tools = None;
    }
    if removed > 0 {
        tracing::info!(
            removed_web_search_tools = removed,
            "current user turn has no search query; serving the request without native WebSearch"
        );
    }
    removed
}

/// 检查请求是否为纯 WebSearch 请求
///
/// 条件：tools 有且只有一个，且是 Anthropic 原生 WebSearch 类型。
pub fn has_web_search_tool(req: &MessagesRequest) -> bool {
    req.tools.as_ref().is_some_and(|tools| {
        tools.len() == 1 && tools.first().is_some_and(is_native_web_search_tool)
    })
}

/// 检查请求是否混用了 Anthropic 原生 WebSearch 和普通客户端工具。
///
/// 当前原生 WebSearch 由服务端 MCP 路径执行；普通工具由客户端执行。混用时如果继续
/// 走普通工具转换，会把 `web_search` 当成普通 `tool_use` 返回给没有执行器的客户端。
pub fn has_mixed_native_web_search_tool(req: &MessagesRequest) -> bool {
    req.tools
        .as_ref()
        .is_some_and(|tools| tools.len() > 1 && tools.iter().any(is_native_web_search_tool))
}

/// 从消息中提取搜索查询
///
/// 只读取最后一个 user turn 内的有效 text，并去除 Claude 的固定搜索前缀。
pub fn extract_search_query(req: &MessagesRequest) -> Option<String> {
    let current_user_message = req
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user")?;
    let text = match &current_user_message.content {
        Value::String(text) => non_empty_trimmed(text),
        Value::Array(blocks) => blocks.iter().rev().find_map(|block| {
            (block.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| block.get("text").and_then(Value::as_str))
                .flatten()
                .and_then(non_empty_trimmed)
        }),
        _ => None,
    }?;
    let query = text
        .rfind(WEB_SEARCH_QUERY_PREFIX)
        .map(|index| &text[index + WEB_SEARCH_QUERY_PREFIX.len()..])
        .unwrap_or(&text)
        .trim();
    (!query.is_empty()).then(|| query.to_string())
}

fn non_empty_trimmed(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// 发给 Kiro MCP web_search 的 query 最大字符数。
///
/// 上游未公开限制：实测约 560 字符的 query 返回 `invalid_tool_input`。这里取保守值 200，
/// 常规搜索词远小于此长度，超长 query 截断后仍保留主要关键词。
const MAX_WEB_SEARCH_QUERY_CHARS: usize = 200;

/// 把 query 截断到 `max_chars` 个字符以内，优先在词边界截断。
///
/// 截断点落在单词中间时回退到前一个空白；若回退会丢掉一半以上内容
/// （如无空格的中文长句），则直接按字符截断。
fn truncate_search_query(query: &str, max_chars: usize) -> String {
    let Some((cut, next)) = query.char_indices().nth(max_chars) else {
        return query.to_string();
    };
    let head = &query[..cut];
    let mid_word = !next.is_whitespace() && !head.ends_with(char::is_whitespace);
    let head = if mid_word {
        match head.rfind(char::is_whitespace) {
            Some(space) if head[..space].chars().count() >= max_chars / 2 => &head[..space],
            _ => head,
        }
    } else {
        head
    };
    head.trim_end().to_string()
}

/// 加入 query 的 `site:` 提示最多覆盖的 allowed 域名数，避免 query 过长。
const MAX_SITE_HINT_DOMAINS: usize = 3;

/// 原生 WebSearch 工具上的 `allowed_domains` / `blocked_domains`。
///
/// Kiro MCP web_search 只接受 query，因此代理在结果侧按域名（含子域名）过滤，
/// 并把 allowed 域名以 `site:` 形式辅助加入 query，提高命中率。
/// 两者同时出现时都生效：先按 allowed 保留，再排除 blocked。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSearchDomainFilter {
    allowed: Vec<String>,
    blocked: Vec<String>,
}

impl WebSearchDomainFilter {
    pub fn from_request(req: &MessagesRequest) -> Self {
        let Some(tool) = req
            .tools
            .as_ref()
            .and_then(|tools| tools.iter().find(|tool| is_native_web_search_tool(tool)))
        else {
            return Self::default();
        };
        let filter = Self {
            allowed: normalize_domains(tool.allowed_domains.as_deref()),
            blocked: normalize_domains(tool.blocked_domains.as_deref()),
        };
        if !filter.allowed.is_empty() && !filter.blocked.is_empty() {
            tracing::info!(
                allowed_domains = ?filter.allowed,
                blocked_domains = ?filter.blocked,
                "native WebSearch declares both allowed_domains and blocked_domains; applying allowed first, then excluding blocked"
            );
        }
        filter
    }

    pub fn is_empty(&self) -> bool {
        self.allowed.is_empty() && self.blocked.is_empty()
    }

    /// 结果 URL（或 MCP 返回的 domain 字段）是否满足过滤条件。
    fn permits(&self, result: &WebSearchResult) -> bool {
        let Some(host) = result_host(result) else {
            // 无法判定域名时：有 allowed 限制则排除，否则保留。
            return self.allowed.is_empty();
        };
        let allowed = self.allowed.is_empty()
            || self
                .allowed
                .iter()
                .any(|domain| host_matches_domain(&host, domain));
        allowed
            && !self
                .blocked
                .iter()
                .any(|domain| host_matches_domain(&host, domain))
    }

    /// 过滤搜索结果，返回被移除的条数。
    fn apply(&self, results: &mut WebSearchResults) -> usize {
        if self.is_empty() {
            return 0;
        }
        let before = results.results.len();
        results.results.retain(|result| self.permits(result));
        before - results.results.len()
    }

    /// 发给 MCP 的 query：allowed 域名较少、且附加后不超过 query 长度上限时，
    /// 附加 `site:` 提示；否则只依赖结果侧过滤。
    fn mcp_query(&self, query: &str) -> String {
        if self.allowed.is_empty() || self.allowed.len() > MAX_SITE_HINT_DOMAINS {
            return query.to_string();
        }
        let sites = self
            .allowed
            .iter()
            .map(|domain| format!("site:{domain}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let combined = format!("{query} {sites}");
        if combined.chars().count() > MAX_WEB_SEARCH_QUERY_CHARS {
            return query.to_string();
        }
        combined
    }
}

/// `max_uses` ≤ 0 不是可服务的限制值：按未设置处理（使用默认行为）并记日志，不报错。
/// 在路由分流前对请求统一改写，本地与外部池看到的是同一份规范化请求。
pub fn normalize_web_search_max_uses(req: &mut MessagesRequest) -> usize {
    let mut normalized = 0;
    for tool in req.tools.iter_mut().flatten() {
        if !is_native_web_search_tool(tool) {
            continue;
        }
        if let Some(max_uses) = tool.max_uses.filter(|max_uses| *max_uses <= 0) {
            tracing::warn!(
                max_uses,
                "ignoring non-positive web_search max_uses; treating it as unset"
            );
            tool.max_uses = None;
            normalized += 1;
        }
    }
    normalized
}

fn normalize_domains(domains: Option<&[String]>) -> Vec<String> {
    let mut normalized: Vec<String> = domains
        .unwrap_or_default()
        .iter()
        .filter_map(|domain| normalize_domain(domain))
        .collect();
    normalized.sort();
    normalized.dedup();
    normalized
}

/// 把 `https://Sub.Example.com/path`、`*.example.com` 等写法统一为 `sub.example.com`。
fn normalize_domain(value: &str) -> Option<String> {
    let lower = value.trim().to_ascii_lowercase();
    let without_scheme = lower
        .split_once("://")
        .map_or(lower.as_str(), |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split(':').next().unwrap_or_default();
    let host = host.trim_start_matches("*.").trim_matches('.');
    (!host.is_empty()).then(|| host.to_string())
}

fn result_host(result: &WebSearchResult) -> Option<String> {
    url::Url::parse(&result.url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .or_else(|| result.domain.as_deref().and_then(normalize_domain))
        .map(|host| host.trim_matches('.').to_string())
        .filter(|host| !host.is_empty())
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// 生成22位大小写字母和数字的随机字符串
fn generate_random_id_22() -> String {
    const CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    (0..22)
        .map(|_| {
            let idx = fastrand::usize(..CHARSET.len());
            CHARSET[idx] as char
        })
        .collect()
}

/// 生成8位小写字母和数字的随机字符串
fn generate_random_id_8() -> String {
    const CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..8)
        .map(|_| {
            let idx = fastrand::usize(..CHARSET.len());
            CHARSET[idx] as char
        })
        .collect()
}

/// 创建 MCP 请求
///
/// ID 格式: web_search_tooluse_{22位随机}_{毫秒时间戳}_{8位随机}
pub fn create_mcp_request(query: &str) -> (String, McpRequest) {
    let random_22 = generate_random_id_22();
    let timestamp = chrono::Utc::now().timestamp_millis();
    let random_8 = generate_random_id_8();

    let request_id = format!(
        "web_search_tooluse_{}_{}_{}",
        random_22, timestamp, random_8
    );

    // tool_use_id 使用相同格式
    let tool_use_id = envelope::server_tool_use_id();

    let request = McpRequest {
        id: request_id,
        jsonrpc: "2.0".to_string(),
        method: "tools/call".to_string(),
        params: McpParams {
            name: "web_search".to_string(),
            arguments: McpArguments {
                query: query.to_string(),
            },
        },
    };

    (tool_use_id, request)
}

/// 解析 MCP 响应中的搜索结果
pub fn parse_search_results(mcp_response: &McpResponse) -> Option<WebSearchResults> {
    if mcp_response.error.is_some() {
        return None;
    }
    let result = mcp_response.result.as_ref()?;
    if result.is_error {
        return None;
    }
    let content = result.content.first()?;

    if content.content_type != "text" {
        return None;
    }

    let parsed = serde_json::from_str::<WebSearchResults>(&content.text).ok()?;
    parsed
        .error
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
        .then_some(parsed)
}

fn parse_mcp_search_response(
    body: &str,
    expected_request_id: &str,
) -> Result<WebSearchResults, WebSearchFailure> {
    let response = serde_json::from_str::<McpResponse>(body).map_err(|_| {
        WebSearchFailure::new(
            WebSearchFailureKind::Protocol,
            "websearch_mcp_malformed_json",
        )
    })?;
    if response.jsonrpc != "2.0" || response.id != expected_request_id {
        return Err(WebSearchFailure::new(
            WebSearchFailureKind::Protocol,
            "websearch_mcp_invalid_envelope",
        ));
    }
    if response.error.is_some() {
        if response
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(Value::as_i64)
            == Some(-32602)
        {
            return Err(WebSearchFailure::new(
                WebSearchFailureKind::InvalidRequest,
                "websearch_mcp_invalid_tool_input",
            ));
        }
        return Err(WebSearchFailure::new(
            WebSearchFailureKind::Upstream,
            "websearch_mcp_rpc_error",
        ));
    }
    let result = response.result.as_ref().ok_or_else(|| {
        WebSearchFailure::new(
            WebSearchFailureKind::Protocol,
            "websearch_mcp_missing_result",
        )
    })?;
    if result.is_error {
        return Err(WebSearchFailure::new(
            WebSearchFailureKind::Upstream,
            "websearch_mcp_tool_error",
        ));
    }
    parse_search_results(&response).ok_or_else(|| {
        WebSearchFailure::new(
            WebSearchFailureKind::Protocol,
            "websearch_mcp_invalid_search_result",
        )
    })
}

/// 生成 WebSearch SSE 响应流
pub fn create_websearch_sse_stream(
    model: String,
    query: String,
    tool_use_id: String,
    search_results: Option<WebSearchResults>,
    summary: String,
    usage: super::cache::CacheUsage,
) -> impl Stream<Item = Result<Bytes, Infallible>> {
    let events = generate_websearch_events(
        &model,
        &query,
        &tool_use_id,
        search_results,
        &summary,
        usage,
    );

    stream::iter(
        events
            .into_iter()
            .map(|e| Ok(Bytes::from(e.to_sse_string()))),
    )
}

fn websearch_result_content(search_results: &Option<WebSearchResults>) -> Value {
    Value::Array(
        search_results
            .as_ref()
            .map(|results| {
                results
                    .results
                    .iter()
                    .map(web_search_result_block)
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// Formatted `published_date`, the `page_age` of a result, in the relative form the official
/// envelope uses ("0 days ago", "4 days ago").
pub(crate) fn result_page_age(result: &WebSearchResult) -> Option<String> {
    // The served API writes the age as elapsed time, and leaves the field null when the crawl
    // never recorded a publication date.
    let published = result
        .published_date
        .and_then(chrono::DateTime::from_timestamp_millis)?;
    let days = (chrono::Utc::now() - published).num_days().max(0);
    Some(match days {
        0 => "0 days ago".to_string(),
        1 => "1 day ago".to_string(),
        n => format!("{n} days ago"),
    })
}

/// Marker inside `encrypted_content` values written by this proxy: the result snippet, base64
/// encoded behind a marker, so a replayed search result can show the model what it found again.
/// The value itself stays a bare base64 string, the shape every official envelope has; an
/// official opaque value (no marker inside) is kept byte for byte and never decoded.
const PROXY_SNIPPET_MARKER: &[u8] = b"krs1 ";

/// The index envelope every official search envelope carries: a fixed 42-byte header whose last
/// field is the search index identifier.
const PROXY_INDEX_UUID: &str = "5d826398-e9cb-4936-8a88-b7926828b7e7";

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn push_bytes_field(out: &mut Vec<u8>, field: u8, payload: &[u8]) {
    out.push((field << 3) | 2);
    push_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn push_uint_field(out: &mut Vec<u8>, field: u8, value: u64) {
    out.push(field << 3);
    push_varint(out, value);
}

fn read_varint(bytes: &[u8], position: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    while *position < bytes.len() {
        let byte = bytes[*position];
        *position += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

/// The `inner.field5` payload of a message framed as `outer.field2`, or the bytes unchanged when
/// the value is not framed that way.
fn framed_inner_field(bytes: &[u8]) -> Option<&[u8]> {
    let mut position = 0;
    let mut inner = None;
    while position < bytes.len() {
        let key = read_varint(bytes, &mut position)?;
        let field = key >> 3;
        let wire = key & 7;
        match wire {
            0 => {
                read_varint(bytes, &mut position)?;
            }
            2 => {
                let length = read_varint(bytes, &mut position)? as usize;
                let end = position.checked_add(length)?;
                let payload = bytes.get(position..end)?;
                if field == 2 && inner.is_none() {
                    inner = Some(payload);
                }
                position = end;
            }
            _ => return None,
        }
    }
    inner
}

fn inner_field(fields: &[u8], wanted: u64) -> Option<&[u8]> {
    let mut position = 0;
    while position < fields.len() {
        let key = read_varint(fields, &mut position)?;
        let field = key >> 3;
        let wire = key & 7;
        match wire {
            0 => {
                read_varint(fields, &mut position)?;
            }
            2 => {
                let length = read_varint(fields, &mut position)? as usize;
                let end = position.checked_add(length)?;
                let payload = fields.get(position..end)?;
                if field == wanted {
                    return Some(payload);
                }
                position = end;
            }
            _ => return None,
        }
    }
    None
}

fn encode_proxy_snippet(snippet: &str) -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha512};
    let mut payload = Vec::with_capacity(PROXY_SNIPPET_MARKER.len() + 4 + snippet.len() + 2048);
    payload.extend_from_slice(PROXY_SNIPPET_MARKER);
    payload.extend_from_slice(&(snippet.len() as u32).to_be_bytes());
    payload.extend_from_slice(snippet.as_bytes());
    let filler = 1024 + (snippet.len() * 7 % 900);
    payload.extend(std::iter::repeat_n(0x41u8, filler));
    let keystream = Sha512::digest(PROXY_SNIPPET_MARKER);
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= keystream[index % keystream.len()];
    }

    // The served envelope is `outer{2: inner, 3: 3}` over
    // `inner{1: index header, 2: nonce, 3: nonce, 4: mac, 5: ciphertext}`. A value that frames the
    // payload any other way reads as a message no client can parse.
    let mut index = Vec::with_capacity(42);
    index.extend_from_slice(&[0x08, 0x16, 0x18, 0x02, 0x22, 0x24]);
    index.extend_from_slice(PROXY_INDEX_UUID.as_bytes());
    let digest = Sha512::digest(&payload);

    let mut inner = Vec::with_capacity(payload.len() + 128);
    push_bytes_field(&mut inner, 1, &index);
    push_bytes_field(&mut inner, 2, &digest[..12]);
    push_bytes_field(&mut inner, 3, &digest[12..24]);
    push_bytes_field(&mut inner, 4, &digest[16..64]);
    push_bytes_field(&mut inner, 5, &payload);

    let mut outer = Vec::with_capacity(inner.len() + 8);
    push_bytes_field(&mut outer, 2, &inner);
    push_uint_field(&mut outer, 3, 3);
    base64::engine::general_purpose::STANDARD.encode(outer)
}

/// The snippet stored in a proxy-written `encrypted_content`; `None` for official values.
pub(crate) fn decode_proxy_snippet(value: &str) -> Option<String> {
    use base64::Engine as _;
    use sha2::{Digest, Sha512};
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()?;
    let framed = framed_inner_field(&decoded)?;
    let mut bytes = inner_field(framed, 5)?.to_vec();
    let keystream = Sha512::digest(PROXY_SNIPPET_MARKER);
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte ^= keystream[index % keystream.len()];
    }
    let rest = bytes.strip_prefix(PROXY_SNIPPET_MARKER)?;
    if rest.len() < 4 {
        return None;
    }
    let length = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
    let snippet = rest.get(4..4 + length)?;
    String::from_utf8(snippet.to_vec())
        .ok()
        .filter(|snippet| !snippet.trim().is_empty())
}

pub(crate) fn web_search_result_block(result: &WebSearchResult) -> Value {
    json!({
           "type": "web_search_result",
           "title": result.title,
           "url": result.url,
    "encrypted_content": result
        .encrypted_content
        .clone()
               .or_else(|| result.snippet.as_deref().map(encode_proxy_snippet))
        .unwrap_or_default(),
           "page_age": result_page_age(result)
       })
}

pub(crate) fn web_search_error_block(error_code: &str) -> Value {
    json!({
        "type": "web_search_tool_result_error",
        "error_code": error_code
    })
}

fn websearch_error_content(error_code: WebSearchToolErrorCode) -> Value {
    json!({
        "type": "web_search_tool_result_error",
        "error_code": error_code.as_str()
    })
}

fn estimated_output_tokens(summary: &str) -> i32 {
    ((summary.chars().count() as i32).saturating_add(3) / 4).max(1)
}

fn generate_websearch_tool_error_summary(
    query: &str,
    error_code: WebSearchToolErrorCode,
) -> String {
    let reason = match error_code {
        WebSearchToolErrorCode::TooManyRequests => "the search service is currently rate limited",
        WebSearchToolErrorCode::InvalidToolInput => {
            "the search request was rejected as invalid tool input"
        }
        WebSearchToolErrorCode::MaxUsesExceeded => "the search use limit was reached",
        WebSearchToolErrorCode::QueryTooLong => "the search query is too long",
        WebSearchToolErrorCode::RequestTooLarge => "the search request is too large",
        WebSearchToolErrorCode::Unavailable => "the search service is temporarily unavailable",
    };
    format!(
        "I couldn't complete the web search for \"{}\" because {}. I can continue without live search results, but the answer may not include current web evidence.",
        query, reason
    )
}

/// Citations for the answer text, one per search hit, in the official
/// `web_search_result_location` shape.
fn websearch_citations(search_content: &Value) -> Value {
    let Some(items) = search_content.as_array() else {
        return Value::Array(Vec::new());
    };
    Value::Array(
        items
            .iter()
            .filter_map(|item| {
                let url = item.get("url").and_then(Value::as_str)?;
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let encrypted = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // The official location always carries both fields: the index the client echoes
                // back, and a non-empty excerpt of the cited passage.
                let cited_text = decode_proxy_snippet(encrypted)
                    .or_else(|| {
                        item.get("snippet")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| title.to_string());
                Some(json!({
                    "type": "web_search_result_location",
                    "url": url,
                    "title": title,
                    "encrypted_index": encrypted,
                    "cited_text": cited_text,
                }))
            })
            .collect(),
    )
}

fn generate_websearch_message_with_content(
    context: &WebSearchResponseContext<'_>,
    search_content: Value,
) -> Value {
    json!({
        "id": envelope::message_id(),
        "type": "message",
        "role": "assistant",
        "model": context.model,
        "content": [
            {
                "type": "text",
                "text": format!("I'll search for \"{}\".", context.query)
            },
            {
                "id": context.tool_use_id,
                "type": "server_tool_use",
                "name": "web_search",
                "input": {"query": context.query},
                "caller": {"type": "direct"}
            },
            {
                "type": "web_search_tool_result",
                "tool_use_id": context.tool_use_id,
                "content": search_content,
                "caller": {"type": "direct"}
            },
            {
                "type": "text",
                "text": context.summary,
                "citations": websearch_citations(&search_content)
            }
        ],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": context.final_usage_json()
    })
}

fn generate_websearch_message(
    model: &str,
    query: &str,
    tool_use_id: &str,
    search_results: Option<WebSearchResults>,
    summary: &str,
    usage: super::cache::CacheUsage,
) -> Value {
    let context = WebSearchResponseContext {
        model,
        query,
        tool_use_id,
        summary,
        usage,
        web_search_requests: 1,
    };
    generate_websearch_message_with_content(&context, websearch_result_content(&search_results))
}

/// 生成 WebSearch SSE 事件序列
fn generate_websearch_events_with_content(
    context: &WebSearchResponseContext<'_>,
    search_content: Value,
) -> Vec<SseEvent> {
    let mut events = Vec::new();
    let message_id = envelope::message_id();

    // 1. message_start
    events.push(SseEvent::new(
        "message_start",
        json!({
            "type": "message_start",
            "message": {
                "id": message_id,
                "type": "message",
                "role": "assistant",
                "model": context.model,
                "content": [],
                "stop_reason": null,
                "usage": context.start_usage_json()
            }
        }),
    ));

    // 2. content_block_start (text - 搜索决策说明, index 0)
    let decision_text = format!("I'll search for \"{}\".", context.query);
    events.push(SseEvent::new(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {
                "type": "text",
                "text": ""
            }
        }),
    ));

    events.push(SseEvent::new(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {
                "type": "text_delta",
                "text": decision_text
            }
        }),
    ));

    events.push(SseEvent::new(
        "content_block_stop",
        json!({
            "type": "content_block_stop",
            "index": 0
        }),
    ));

    // 3. content_block_start (server_tool_use, index 1)
    // The served API opens every tool block with an empty `input` and streams the arguments
    // through `input_json_delta`, server tools included.
    events.push(SseEvent::new(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 1,
            "content_block": {
                "id": context.tool_use_id,
                "type": "server_tool_use",
                "name": "web_search",
                "input": {},
                "caller": {"type": "direct"}
            }
        }),
    ));

    events.push(SseEvent::new(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": 1,
            "delta": {
                "type": "input_json_delta",
                "partial_json": json!({"query": context.query}).to_string()
            }
        }),
    ));

    // 4. content_block_stop (server_tool_use)
    events.push(SseEvent::new(
        "content_block_stop",
        json!({
            "type": "content_block_stop",
            "index": 1
        }),
    ));

    // 5. content_block_start (web_search_tool_result, index 2)
    events.push(SseEvent::new(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 2,
            "content_block": {
                "type": "web_search_tool_result",
                "tool_use_id": context.tool_use_id,
                "content": search_content,
                "caller": {"type": "direct"}
            }
        }),
    ));

    // 6. content_block_stop (web_search_tool_result)
    events.push(SseEvent::new(
        "content_block_stop",
        json!({
            "type": "content_block_stop",
            "index": 2
        }),
    ));

    // 7. content_block_start (text, index 3)
    events.push(SseEvent::new(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": 3,
            "content_block": {
                "type": "text",
                "text": ""
            }
        }),
    ));

    // 分块发送文本
    let mut chars = context.summary.chars();
    loop {
        let text = chars.by_ref().take(100).collect::<String>();
        if text.is_empty() {
            break;
        }
        events.push(SseEvent::new(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 3,
                "delta": {
                    "type": "text_delta",
                    "text": text
                }
            }),
        ));
    }

    // 9. content_block_stop (text)
    events.push(SseEvent::new(
        "content_block_stop",
        json!({
            "type": "content_block_stop",
            "index": 3
        }),
    ));

    // 10. message_delta
    // 官方 API 的 message_delta.delta 中没有 stop_sequence 字段
    events.push(SseEvent::new(
        "message_delta",
        json!({
            "type": "message_delta",
            "delta": {
                "stop_reason": "end_turn"
            },
            "usage": context.final_usage_json()
        }),
    ));

    // 11. message_stop
    events.push(SseEvent::new(
        "message_stop",
        json!({
            "type": "message_stop"
        }),
    ));

    events
}

/// 生成 WebSearch SSE 事件序列
fn generate_websearch_events(
    model: &str,
    query: &str,
    tool_use_id: &str,
    search_results: Option<WebSearchResults>,
    summary: &str,
    usage: super::cache::CacheUsage,
) -> Vec<SseEvent> {
    let context = WebSearchResponseContext {
        model,
        query,
        tool_use_id,
        summary,
        usage,
        web_search_requests: 1,
    };
    generate_websearch_events_with_content(&context, websearch_result_content(&search_results))
}

fn create_websearch_tool_error_outcome(
    context: &WebSearchResponseContext<'_>,
    error_code: WebSearchToolErrorCode,
    internal_reason: &'static str,
    stream_response: bool,
    request_id: &str,
) -> WebSearchToolErrorOutcome {
    let output_tokens = estimated_output_tokens(context.summary);
    let reported_usage = context.usage;
    let search_content = websearch_error_content(error_code);
    let response = if stream_response {
        let events = generate_websearch_events_with_content(context, search_content);
        envelope::sse_builder_with_id(request_id)
            .body(Body::from_stream(stream::iter(events.into_iter().map(
                |event| Ok::<_, Infallible>(Bytes::from(event.to_sse_string())),
            ))))
            .unwrap()
    } else {
        envelope::json_response_with_id(
            StatusCode::OK,
            generate_websearch_message_with_content(context, search_content),
            request_id,
            None,
        )
    };
    WebSearchToolErrorOutcome {
        response,
        output_tokens,
        reported_usage,
        error_code: error_code.as_str(),
        internal_reason,
    }
}

/// 生成搜索结果摘要
fn generate_search_summary(query: &str, results: &Option<WebSearchResults>) -> String {
    let mut summary = format!("Here are the search results for \"{}\":\n\n", query);

    if let Some(results) = results {
        if results.results.is_empty() {
            summary.push_str("No results found.\n");
        }
        for (i, result) in results.results.iter().enumerate() {
            summary.push_str(&format!("{}. **{}**\n", i + 1, result.title));
            if let Some(ref snippet) = result.snippet {
                // 截断过长的摘要（安全处理 UTF-8 多字节字符）
                let truncated = match snippet.char_indices().nth(200) {
                    Some((idx, _)) => format!("{}...", &snippet[..idx]),
                    None => snippet.clone(),
                };
                summary.push_str(&format!("   {}\n", truncated));
            }
            summary.push_str(&format!("   Source: {}\n\n", result.url));
        }
    } else {
        summary.push_str("No results found.\n");
    }

    summary.push_str("\nPlease note that these are web search results and may not be fully accurate or up-to-date.");

    summary
}

/// 处理 WebSearch 请求
pub async fn handle_websearch_request(context: WebSearchRequestContext<'_>) -> WebSearchOutcome {
    let payload = context.payload;
    let request_id = context.request_id;
    let error_id = context.error_id;
    let input_tokens = context.input_tokens;

    // 1. 提取搜索查询
    let query = match extract_search_query(payload) {
        Some(q) => q,
        None => {
            return WebSearchFailure::new(
                WebSearchFailureKind::InvalidRequest,
                "websearch_missing_user_query",
            )
            .into_outcome(request_id, error_id);
        }
    };

    // Kiro MCP 对过长 query 返回 invalid_tool_input，先截断到安全长度。
    let original_query_chars = query.chars().count();
    let query = truncate_search_query(&query, MAX_WEB_SEARCH_QUERY_CHARS);
    if query.chars().count() < original_query_chars {
        tracing::warn!(
            request_id,
            original_query_chars,
            truncated_query_chars = query.chars().count(),
            max_query_chars = MAX_WEB_SEARCH_QUERY_CHARS,
            "native WebSearch query truncated to upstream-safe length"
        );
    }

    tracing::info!(
        request_id,
        query_bytes = query.len(),
        "handling native WebSearch request"
    );

    // 2. 创建 MCP 请求（allowed_domains 以 site: 提示辅助加入 query）
    let domain_filter = WebSearchDomainFilter::from_request(payload);
    let (tool_use_id, mcp_request) = create_mcp_request(&domain_filter.mcp_query(&query));

    // 3. 调用 Kiro MCP API
    let (mut search_results, attribution) = match call_mcp_api(
        &context.provider,
        &mcp_request,
        context.inference_attempt_budget,
        context.attribution_sink,
        request_id,
    )
    .await
    {
        Ok(result) => result,
        Err(failure) => {
            if let Some(control) = failure.control {
                return WebSearchOutcome::Control(*control);
            }
            tracing::warn!(
                request_id,
                failure = failure.internal_reason,
                "native WebSearch MCP request failed"
            );
            let tool_error = should_continue_after_websearch_failure(&failure).then(|| {
                let error_code = websearch_tool_error_code_for_failure(&failure);
                let summary = generate_websearch_tool_error_summary(&query, error_code);
                let usage = map_websearch_usage(
                    context.usage_mapper,
                    input_tokens,
                    estimated_output_tokens(&summary),
                );
                let response_context = WebSearchResponseContext {
                    model: context.display_model,
                    query: &query,
                    tool_use_id: &tool_use_id,
                    summary: &summary,
                    usage,
                    web_search_requests: 0,
                };
                create_websearch_tool_error_outcome(
                    &response_context,
                    error_code,
                    failure.internal_reason,
                    payload.stream,
                    request_id,
                )
            });
            return failure.into_outcome_with_tool_error(request_id, error_id, tool_error);
        }
    };

    // 4. 按 allowed_domains / blocked_domains 过滤结果（含子域名）。
    let filtered_out = domain_filter.apply(&mut search_results);
    if !domain_filter.is_empty() {
        tracing::info!(
            request_id,
            allowed_domains = domain_filter.allowed.len(),
            blocked_domains = domain_filter.blocked.len(),
            filtered_out,
            remaining = search_results.results.len(),
            "applied native WebSearch domain filters to MCP results"
        );
    }

    // 5. 按 Anthropic `stream` 语义生成响应。
    let model = context.display_model.to_string();
    let search_results = Some(search_results);
    let summary = generate_search_summary(&query, &search_results);
    let output_tokens = estimated_output_tokens(&summary);
    let reported_usage = map_websearch_usage(context.usage_mapper, input_tokens, output_tokens);
    let response = if payload.stream {
        let stream = create_websearch_sse_stream(
            model,
            query,
            tool_use_id,
            search_results,
            summary,
            reported_usage,
        );
        envelope::sse_builder_with_id(request_id)
            .body(Body::from_stream(stream))
            .unwrap()
    } else {
        envelope::json_response_with_id(
            StatusCode::OK,
            generate_websearch_message(
                &model,
                &query,
                &tool_use_id,
                search_results,
                &summary,
                reported_usage,
            ),
            request_id,
            None,
        )
    };
    WebSearchOutcome::Success {
        response,
        raw_input_tokens: input_tokens,
        output_tokens,
        reported_usage,
        attribution,
        web_search_requests: 1,
    }
}

/// Whether the current user turn is a Claude Code WebSearch sub-request
/// (`Perform a web search for the query: ...`), which always expects a search.
pub(crate) fn is_claude_code_search_request(req: &MessagesRequest) -> bool {
    let Some(message) = req.messages.iter().rev().find(|m| m.role == "user") else {
        return false;
    };
    let starts = |text: &str| text.contains(WEB_SEARCH_QUERY_PREFIX);
    match &message.content {
        Value::String(text) => starts(text),
        Value::Array(blocks) => blocks.iter().any(|block| {
            block.get("type").and_then(Value::as_str) == Some("text")
                && block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(starts)
        }),
        _ => false,
    }
}

/// Claude Code's built-in `WebSearch` is a client-side tool in current CLI releases:
/// the CLI sends a dedicated search sub-request with an empty `tools` array instead
/// of Anthropic's `web_search_20250305` declaration.  Model-driven mode needs the
/// server-side declaration to enter the existing MCP agent loop, so add it only for
/// that exact protocol-shaped sub-request. Returns whether a tool was inserted.
pub(crate) fn ensure_claude_code_web_search_tool(req: &mut MessagesRequest) -> bool {
    if !is_claude_code_search_request(req) || has_native_web_search_tool(req) {
        return false;
    }

    let tools = req.tools.get_or_insert_with(Vec::new);
    if tools.iter().any(is_native_web_search_tool) {
        return false;
    }
    // A client that declares its own `web_search` tool runs that tool itself: the answer is a
    // `tool_use` block, not the server-side result stream this path produces.
    if tools
        .iter()
        .any(|tool| tool.name == "web_search" && tool.tool_type.is_none())
    {
        return false;
    }
    tools.push(crate::anthropic::types::Tool {
        tool_type: Some("web_search_20250305".to_string()),
        name: "web_search".to_string(),
        description: String::new(),
        input_schema: std::collections::HashMap::new(),
        max_uses: Some(3),
        allowed_domains: None,
        blocked_domains: None,
        configs: None,
        cache_control: None,
    });
    true
}

/// `max_uses` of the request's native web_search tool, if set.
pub(crate) fn native_web_search_max_uses(req: &MessagesRequest) -> Option<i32> {
    req.tools
        .iter()
        .flatten()
        .find(|tool| is_native_web_search_tool(tool))
        .and_then(|tool| tool.max_uses)
}

/// Runs one search for the model-driven mode: query truncation and domain filters as in the
/// template mode. Errors are returned as the Anthropic `web_search_tool_result_error` code.
pub(crate) enum SearchExecutionError {
    Tool(&'static str),
    Control(Box<super::pool_screening::PoolScreeningControl>),
}

pub(crate) async fn execute_search(
    provider: &crate::kiro::provider::KiroProvider,
    payload: &MessagesRequest,
    query: &str,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    attribution_sink: Arc<McpCallAttributionSink>,
    request_id: &str,
) -> Result<Vec<WebSearchResult>, SearchExecutionError> {
    let query = truncate_search_query(query, MAX_WEB_SEARCH_QUERY_CHARS);
    let domain_filter = WebSearchDomainFilter::from_request(payload);
    let (_, mcp_request) = create_mcp_request(&domain_filter.mcp_query(&query));
    match call_mcp_api(
        provider,
        &mcp_request,
        inference_attempt_budget,
        attribution_sink,
        request_id,
    )
    .await
    {
        Ok((mut results, _)) => {
            domain_filter.apply(&mut results);
            rank_by_source_authority(&mut results);
            Ok(results.results)
        }
        Err(failure) => {
            tracing::warn!(
                request_id,
                failure = failure.internal_reason,
                "model-driven WebSearch search failed"
            );
            if let Some(control) = failure.control {
                return Err(SearchExecutionError::Control(control));
            }
            Err(SearchExecutionError::Tool(
                websearch_tool_error_code_for_failure(&failure).as_str(),
            ))
        }
    }
}

/// 把一手报道排在聚合站前面。
///
/// 搜索后端会把内容农场和二手聚合站和真实报道混在一起返回，顺序就是它给的顺序。官方
/// WebSearch 的结果以一手来源开头，所以这里做一个稳定排序：已知的通讯社、主流媒体和
/// 一手技术来源在前，其余保持搜索后端给的相对顺序。
fn rank_by_source_authority(results: &mut WebSearchResults) {
    /// 一手报道、通讯社和专业媒体。
    const PRIMARY: &[&str] = &[
        "reuters.com",
        "apnews.com",
        "afp.com",
        "bbc.com",
        "bbc.co.uk",
        "nytimes.com",
        "wsj.com",
        "ft.com",
        "bloomberg.com",
        "theguardian.com",
        "washingtonpost.com",
        "economist.com",
        "npr.org",
        "cnbc.com",
        "cnn.com",
        "nbcnews.com",
        "cbsnews.com",
        "abcnews.go.com",
        "usatoday.com",
        "latimes.com",
        "politico.com",
        "axios.com",
        "semafor.com",
        "theinformation.com",
        "techcrunch.com",
        "theverge.com",
        "arstechnica.com",
        "wired.com",
        "engadget.com",
        "zdnet.com",
        "cnet.com",
        "venturebeat.com",
        "technologyreview.com",
        "spectrum.ieee.org",
        "nature.com",
        "science.org",
        "sciencedaily.com",
        "statnews.com",
        "arxiv.org",
        "github.com",
        "wikipedia.org",
        "aljazeera.com",
        "dw.com",
        "france24.com",
        "scmp.com",
        "nikkei.com",
        "forbes.com",
        "nypost.com",
    ];
    results.results.sort_by_key(|result| {
        let host = result
            .url
            .split_once("://")
            .map_or(result.url.as_str(), |(_, rest)| rest)
            .split('/')
            .next()
            .unwrap_or_default()
            .trim_start_matches("www.")
            .to_ascii_lowercase();
        u8::from(
            !PRIMARY
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}"))),
        )
    });
}

/// 调用 Kiro MCP API
async fn call_mcp_api(
    provider: &crate::kiro::provider::KiroProvider,
    request: &McpRequest,
    inference_attempt_budget: Arc<InferenceAttemptBudget>,
    attribution_sink: Arc<McpCallAttributionSink>,
    request_id: &str,
) -> Result<(WebSearchResults, McpCallAttribution), WebSearchFailure> {
    let request_body = serde_json::to_string(request).map_err(|_| {
        WebSearchFailure::new(
            WebSearchFailureKind::InvalidRequest,
            "websearch_mcp_request_serialization",
        )
    })?;
    let response = provider
        .call_mcp_with_attribution_sink(
            &request_body,
            inference_attempt_budget.clone(),
            attribution_sink,
            Some(request_id),
        )
        .await
        .map_err(|error| WebSearchFailure::from_provider_error(&error))?;
    if let Some(policy) = inference_attempt_budget.pool_screening() {
        policy.mark_replay_unsafe();
    }
    let (response, completion) = response.into_parts();

    let response_status = response.status();
    let response_headers = crate::diagnostics::capture::is_active()
        .then(|| crate::diagnostics::capture::http_headers_json(response.headers()));
    let body = match response_bytes_with_limit_and_body_timeout(
        response,
        provider
            .runtime_config_snapshot()
            .kiro_upstream_response_timeout_secs,
        MAX_MCP_RESPONSE_BYTES,
    )
    .await
    {
        Ok(body) => body,
        Err(error) => {
            let (completion_kind, failure) = match error {
                HttpSendError::ResponseBodyTimeout { .. }
                | HttpSendError::ResponseHeaderTimeout { .. } => (
                    McpCallFailureKind::Timeout,
                    WebSearchFailure::new(
                        WebSearchFailureKind::Timeout,
                        "websearch_mcp_body_timeout",
                    ),
                ),
                HttpSendError::ResponseBodyTooLarge { .. } => (
                    McpCallFailureKind::ResponseTooLarge,
                    WebSearchFailure::new(
                        WebSearchFailureKind::Protocol,
                        "websearch_mcp_response_too_large",
                    ),
                ),
                HttpSendError::Request(_) => (
                    McpCallFailureKind::BodyRead,
                    WebSearchFailure::new(
                        WebSearchFailureKind::Upstream,
                        "websearch_mcp_body_read",
                    ),
                ),
            };
            completion.report_failure(completion_kind);
            return Err(failure.with_attribution(completion.attribution()));
        }
    };
    if let Some(headers) = response_headers {
        crate::diagnostics::capture::record("mcp_response_body", Some(request_id), || {
            serde_json::json!({
                "status": response_status.as_u16(),
                "headers": headers,
                "body": crate::diagnostics::capture::body_json(&body),
            })
        });
    }
    let body = match std::str::from_utf8(&body) {
        Ok(body) => body,
        Err(_) => {
            completion.report_failure(McpCallFailureKind::Protocol);
            return Err(WebSearchFailure::new(
                WebSearchFailureKind::Protocol,
                "websearch_mcp_non_utf8_response",
            )
            .with_attribution(completion.attribution()));
        }
    };
    match parse_mcp_search_response(body, &request.id) {
        Ok(results) => {
            completion.report_success();
            Ok((results, completion.attribution()))
        }
        Err(failure) => {
            let completion_kind = match failure.kind {
                WebSearchFailureKind::Scheduler => McpCallFailureKind::Scheduler,
                WebSearchFailureKind::InvalidRequest => McpCallFailureKind::InvalidRequest,
                WebSearchFailureKind::RateLimit => McpCallFailureKind::RateLimit,
                WebSearchFailureKind::Timeout => McpCallFailureKind::Timeout,
                WebSearchFailureKind::AttemptLimit => McpCallFailureKind::AttemptLimit,
                WebSearchFailureKind::Upstream => McpCallFailureKind::Upstream,
                WebSearchFailureKind::Protocol => McpCallFailureKind::Protocol,
            };
            completion.report_failure(completion_kind);
            Err(failure.with_attribution(completion.attribution()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::types::{Message, Tool};
    use axum::body::to_bytes;

    fn request_with(
        messages: Vec<Message>,
        tool_type: Option<&str>,
        stream: bool,
    ) -> MessagesRequest {
        MessagesRequest {
            model: "claude-sonnet-4".to_string(),
            max_tokens: 1024,
            messages,
            stream,
            system: None,
            tools: Some(vec![Tool {
                tool_type: tool_type.map(str::to_string),
                name: "web_search".to_string(),
                description: String::new(),
                input_schema: Default::default(),
                max_uses: Some(8),
                cache_control: None,
                allowed_domains: None,
                blocked_domains: None,
                configs: None,
            }]),
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        }
    }

    #[test]
    fn test_has_web_search_tool_only_one() {
        let req = MessagesRequest {
            model: "claude-sonnet-4".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: serde_json::json!("test"),
            }],
            stream: true,
            system: None,
            tools: Some(vec![Tool {
                tool_type: Some("web_search_20250305".to_string()),
                name: "web_search".to_string(),
                description: String::new(),
                input_schema: Default::default(),
                max_uses: Some(8),
                cache_control: None,
                allowed_domains: None,
                blocked_domains: None,
                configs: None,
            }]),
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };

        assert!(has_web_search_tool(&req));
        assert!(has_native_web_search_tool(&req));
    }

    #[test]
    fn claude_code_search_subrequest_gets_native_tool_bridge() {
        let mut req = MessagesRequest {
            model: "sonnet".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: serde_json::json!(
                    "Perform a web search for the query: latest Rust release"
                ),
            }],
            stream: true,
            system: None,
            tools: Some(Vec::new()),
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };

        assert!(ensure_claude_code_web_search_tool(&mut req));
        assert!(has_native_web_search_tool(&req));
        assert_eq!(req.tools.as_ref().map(Vec::len), Some(1));
        assert_eq!(req.tools.as_ref().unwrap()[0].name, "web_search");
        assert!(!ensure_claude_code_web_search_tool(&mut req));
    }

    fn domain_request(allowed: Option<&[&str]>, blocked: Option<&[&str]>) -> MessagesRequest {
        let mut req = request_with(
            vec![Message {
                role: "user".to_string(),
                content: json!("query"),
            }],
            Some("web_search_20250305"),
            false,
        );
        let tool = &mut req.tools.as_mut().expect("tools")[0];
        let to_vec = |domains: &[&str]| domains.iter().map(|d| d.to_string()).collect();
        tool.allowed_domains = allowed.map(to_vec);
        tool.blocked_domains = blocked.map(to_vec);
        req
    }

    fn search_result(url: &str, domain: Option<&str>) -> WebSearchResult {
        WebSearchResult {
            title: url.to_string(),
            url: url.to_string(),
            snippet: None,
            encrypted_content: None,
            encrypted_index: None,
            published_date: None,
            id: None,
            domain: domain.map(str::to_string),
            max_verbatim_word_limit: None,
            public_domain: None,
        }
    }

    fn results_of(urls: &[&str]) -> WebSearchResults {
        WebSearchResults {
            results: urls.iter().map(|url| search_result(url, None)).collect(),
            total_results: None,
            query: None,
            error: None,
        }
    }

    #[test]
    fn allowed_domains_keep_matching_hosts_and_subdomains_only() {
        let req = domain_request(Some(&["https://Example.com/docs", "*.rust-lang.org"]), None);
        let filter = WebSearchDomainFilter::from_request(&req);
        let mut results = results_of(&[
            "https://example.com/a",
            "https://docs.example.com/b",
            "https://notexample.com/c",
            "https://doc.rust-lang.org/std",
            "https://evil.com/?q=example.com",
            "not a url",
        ]);

        assert_eq!(filter.apply(&mut results), 3);
        let urls: Vec<&str> = results.results.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.com/a",
                "https://docs.example.com/b",
                "https://doc.rust-lang.org/std"
            ]
        );
        assert_eq!(
            filter.mcp_query("rust news"),
            "rust news site:example.com OR site:rust-lang.org"
        );
    }

    #[test]
    fn blocked_domains_remove_matching_hosts_and_subdomains() {
        let req = domain_request(None, Some(&["reddit.com"]));
        let filter = WebSearchDomainFilter::from_request(&req);
        let mut results = results_of(&[
            "https://www.reddit.com/r/rust",
            "https://reddit.com/",
            "https://notreddit.com/",
        ]);
        results
            .results
            .push(search_result("", Some("old.reddit.com")));

        assert_eq!(filter.apply(&mut results), 3);
        assert_eq!(results.results.len(), 1);
        assert_eq!(results.results[0].url, "https://notreddit.com/");
        // blocked 不改写 query。
        assert_eq!(filter.mcp_query("rust"), "rust");
    }

    #[test]
    fn allowed_and_blocked_domains_both_apply_when_declared_together() {
        let req = domain_request(Some(&["example.com"]), Some(&["ads.example.com"]));
        let filter = WebSearchDomainFilter::from_request(&req);
        let mut results = results_of(&[
            "https://example.com/a",
            "https://docs.example.com/b",
            "https://ads.example.com/c",
            "https://x.ads.example.com/d",
            "https://other.com/e",
        ]);

        assert_eq!(filter.apply(&mut results), 3);
        let urls: Vec<&str> = results.results.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://example.com/a", "https://docs.example.com/b"]
        );
        assert_eq!(filter.mcp_query("q"), "q site:example.com");
    }

    #[test]
    fn non_positive_max_uses_is_treated_as_unset() {
        for max_uses in [0, -3] {
            let mut req = domain_request(None, None);
            req.tools.as_mut().expect("tools")[0].max_uses = Some(max_uses);

            assert_eq!(normalize_web_search_max_uses(&mut req), 1);
            assert_eq!(req.tools.as_ref().expect("tools")[0].max_uses, None);
            assert!(has_web_search_tool(&req));
        }

        let mut req = domain_request(None, None);
        req.tools.as_mut().expect("tools")[0].max_uses = Some(5);
        assert_eq!(normalize_web_search_max_uses(&mut req), 0);
        assert_eq!(req.tools.as_ref().expect("tools")[0].max_uses, Some(5));
    }

    #[test]
    fn empty_domain_filters_are_a_no_op() {
        let filter = WebSearchDomainFilter::from_request(&domain_request(None, None));
        assert!(filter.is_empty());
        let mut results = results_of(&["https://x.com"]);
        assert_eq!(filter.apply(&mut results), 0);
        assert_eq!(filter.mcp_query("q"), "q");
    }

    #[test]
    fn long_search_query_is_truncated_on_word_boundary() {
        let short = "tokio spawn_blocking";
        assert_eq!(
            truncate_search_query(short, MAX_WEB_SEARCH_QUERY_CHARS),
            short
        );

        let long = format!(
            "tokio spawn_blocking thread pool{}",
            " with detailed explanation of blocking tasks".repeat(12)
        );
        assert!(long.chars().count() > 500);
        let truncated = truncate_search_query(&long, MAX_WEB_SEARCH_QUERY_CHARS);
        assert!(truncated.chars().count() <= MAX_WEB_SEARCH_QUERY_CHARS);
        assert!(long.starts_with(&truncated));
        // 截断点之后紧跟空白，说明没有切断单词。
        assert!(long[truncated.len()..].starts_with(' '));
        assert!(!truncated.ends_with(' '));
    }

    #[test]
    fn long_query_without_spaces_is_truncated_by_chars() {
        let long = "中文长查询".repeat(60);
        let truncated = truncate_search_query(&long, MAX_WEB_SEARCH_QUERY_CHARS);
        assert_eq!(truncated.chars().count(), MAX_WEB_SEARCH_QUERY_CHARS);
        assert!(long.starts_with(&truncated));
    }

    #[test]
    fn site_hint_is_skipped_when_it_would_exceed_query_limit() {
        let req = domain_request(Some(&["example.com"]), None);
        let filter = WebSearchDomainFilter::from_request(&req);
        let query = "q".repeat(MAX_WEB_SEARCH_QUERY_CHARS - 5);
        assert_eq!(filter.mcp_query(&query), query);
    }

    #[test]
    fn many_allowed_domains_skip_site_hint_but_still_filter() {
        let req = domain_request(Some(&["a.com", "b.com", "c.com", "d.com"]), None);
        let filter = WebSearchDomainFilter::from_request(&req);
        assert_eq!(filter.mcp_query("q"), "q");
        let mut results = results_of(&["https://d.com/x", "https://e.com/y"]);
        assert_eq!(filter.apply(&mut results), 1);
    }

    #[test]
    fn native_websearch_detection_accepts_current_official_versions() {
        for tool_type in [
            "web_search_20250305",
            "web_search_20260209",
            "web_search_20260318",
        ] {
            let req = request_with(
                vec![Message {
                    role: "user".to_string(),
                    content: json!("query"),
                }],
                Some(tool_type),
                true,
            );
            assert!(has_web_search_tool(&req), "{tool_type}");
            assert!(has_native_web_search_tool(&req), "{tool_type}");
            assert!(!has_unlisted_native_web_search_tool_type(&req));
        }
    }

    #[test]
    fn native_websearch_detection_accepts_future_version_format_as_basic_websearch() {
        let req = request_with(
            vec![Message {
                role: "user".to_string(),
                content: json!("query"),
            }],
            Some("web_search_20270101"),
            true,
        );
        assert!(has_web_search_tool(&req));
        assert!(has_native_web_search_tool(&req));
        assert!(has_unlisted_native_web_search_tool_type(&req));
    }

    #[test]
    fn native_websearch_detection_never_hijacks_same_named_custom_tool_for_five_rounds() {
        for _ in 0..5 {
            let custom = request_with(
                vec![Message {
                    role: "user".to_string(),
                    content: json!("query"),
                }],
                None,
                true,
            );
            let native = request_with(
                vec![Message {
                    role: "user".to_string(),
                    content: json!("query"),
                }],
                Some("web_search_20250305"),
                true,
            );

            assert!(!has_web_search_tool(&custom));
            assert!(!has_native_web_search_tool(&custom));
            assert!(has_web_search_tool(&native));
            assert!(has_native_web_search_tool(&native));
        }
    }

    #[test]
    fn test_has_web_search_tool_multiple_tools() {
        use crate::anthropic::types::{Message, Tool};

        let req = MessagesRequest {
            model: "claude-sonnet-4".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: serde_json::json!("test"),
            }],
            stream: true,
            system: None,
            tools: Some(vec![
                Tool {
                    tool_type: Some("web_search_20250305".to_string()),
                    name: "web_search".to_string(),
                    description: String::new(),
                    input_schema: Default::default(),
                    max_uses: Some(8),
                    cache_control: None,
                    allowed_domains: None,
                    blocked_domains: None,
                    configs: None,
                },
                Tool {
                    tool_type: None,
                    name: "other_tool".to_string(),
                    description: "Other tool".to_string(),
                    input_schema: Default::default(),
                    max_uses: None,
                    cache_control: None,
                    allowed_domains: None,
                    blocked_domains: None,
                    configs: None,
                },
            ]),
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };

        // 多个工具时不应该被识别为纯 websearch 请求
        assert!(!has_web_search_tool(&req));
        assert!(has_native_web_search_tool(&req));
        assert!(has_mixed_native_web_search_tool(&req));
    }

    #[test]
    fn mixed_native_websearch_detection_never_hijacks_same_named_custom_tool() {
        let custom_with_peer = MessagesRequest {
            model: "claude-sonnet-4".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: serde_json::json!("test"),
            }],
            stream: true,
            system: None,
            tools: Some(vec![
                Tool {
                    tool_type: None,
                    name: "web_search".to_string(),
                    description: "Client-side same-name custom tool".to_string(),
                    input_schema: Default::default(),
                    max_uses: None,
                    cache_control: None,
                    allowed_domains: None,
                    blocked_domains: None,
                    configs: None,
                },
                Tool {
                    tool_type: None,
                    name: "fixture".to_string(),
                    description: "Other tool".to_string(),
                    input_schema: Default::default(),
                    max_uses: None,
                    cache_control: None,
                    allowed_domains: None,
                    blocked_domains: None,
                    configs: None,
                },
            ]),
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };

        assert!(!has_web_search_tool(&custom_with_peer));
        assert!(!has_native_web_search_tool(&custom_with_peer));
        assert!(!has_mixed_native_web_search_tool(&custom_with_peer));
    }

    #[test]
    fn test_extract_search_query_with_prefix() {
        use crate::anthropic::types::Message;

        let req = MessagesRequest {
            model: "claude-sonnet-4".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: serde_json::json!([{
                    "type": "text",
                    "text": "Perform a web search for the query: rust latest version 2026"
                }]),
            }],
            stream: true,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };

        let query = extract_search_query(&req);
        // 前缀应该被去除
        assert_eq!(query, Some("rust latest version 2026".to_string()));
    }

    #[test]
    fn test_extract_search_query_plain_text() {
        use crate::anthropic::types::Message;

        let req = MessagesRequest {
            model: "claude-sonnet-4".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: serde_json::json!("What is the weather today?"),
            }],
            stream: true,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
            context_management: None,
        };

        let query = extract_search_query(&req);
        assert_eq!(query, Some("What is the weather today?".to_string()));
    }

    #[test]
    fn extracts_last_valid_user_text_instead_of_first_message_for_five_rounds() {
        for _ in 0..5 {
            let req = request_with(
                vec![
                    Message {
                        role: "user".to_string(),
                        content: json!("stale query"),
                    },
                    Message {
                        role: "assistant".to_string(),
                        content: json!("assistant text must not become the query"),
                    },
                    Message {
                        role: "user".to_string(),
                        content: json!([
                            {"type": "tool_result", "tool_use_id": "tool-1", "content": "ignored"},
                            {"type": "text", "text": "  Perform a web search for the query: current query  "}
                        ]),
                    },
                    Message {
                        role: "assistant".to_string(),
                        content: json!("trailing assistant text"),
                    },
                ],
                Some("web_search_20250305"),
                true,
            );

            assert_eq!(extract_search_query(&req).as_deref(), Some("current query"));
        }
    }

    #[test]
    fn requests_without_a_current_query_drop_native_web_search_tools() {
        let tool_result_turn = || Message {
            role: "user".to_string(),
            content: json!([{
                "type": "tool_result",
                "tool_use_id": "tool-1",
                "content": "no search text here"
            }]),
        };
        let mut pure = request_with(vec![tool_result_turn()], Some("web_search_20250305"), false);
        assert_eq!(strip_native_web_search_tools_without_query(&mut pure), 1);
        assert!(pure.tools.is_none());
        assert!(!has_native_web_search_tool(&pure));

        let mut with_query = request_with(
            vec![Message {
                role: "user".to_string(),
                content: json!("rust release notes"),
            }],
            Some("web_search_20250305"),
            false,
        );
        assert_eq!(
            strip_native_web_search_tools_without_query(&mut with_query),
            0
        );
        assert!(has_native_web_search_tool(&with_query));
    }

    #[test]
    fn latest_user_turn_without_text_never_reuses_a_stale_query_for_five_rounds() {
        for round in 1..=5 {
            let req = request_with(
                vec![
                    Message {
                        role: "user".to_string(),
                        content: json!(format!("stale-query-{round}")),
                    },
                    Message {
                        role: "assistant".to_string(),
                        content: json!("old answer"),
                    },
                    Message {
                        role: "user".to_string(),
                        content: json!([{
                            "type": "tool_result",
                            "tool_use_id": format!("tool-{round}"),
                            "content": "current turn has no search query"
                        }]),
                    },
                ],
                Some("web_search_20250305"),
                round % 2 == 0,
            );

            assert_eq!(
                extract_search_query(&req),
                None,
                "round {round}: current user turn without text must not fall back to stale history"
            );
        }
    }

    #[test]
    fn extracts_current_query_after_twenty_and_one_hundred_tool_cycles_for_five_rounds() {
        for tool_cycles in [20, 100] {
            for round in 1..=5 {
                let mut messages = Vec::with_capacity(tool_cycles * 2 + 2);
                messages.push(Message {
                    role: "user".to_string(),
                    content: json!(format!("stale-first-query-{round}")),
                });
                for cycle in 0..tool_cycles {
                    messages.push(Message {
                        role: "assistant".to_string(),
                        content: json!([{
                            "type": "tool_use",
                            "id": format!("tool-{cycle}"),
                            "name": "fixture",
                            "input": {"cycle": cycle}
                        }]),
                    });
                    messages.push(Message {
                        role: "user".to_string(),
                        content: json!([{
                            "type": "tool_result",
                            "tool_use_id": format!("tool-{cycle}"),
                            "content": format!("result-{cycle}")
                        }]),
                    });
                }
                let expected = format!("current-query-{tool_cycles}-{round}");
                messages.push(Message {
                    role: "user".to_string(),
                    content: json!([{
                        "type": "text",
                        "text": format!("{WEB_SEARCH_QUERY_PREFIX} {expected}")
                    }]),
                });

                let request = request_with(messages, Some("web_search_20250305"), true);
                assert_eq!(
                    extract_search_query(&request).as_deref(),
                    Some(expected.as_str())
                );
            }
        }
    }

    #[test]
    fn mcp_error_and_malformed_payloads_are_not_empty_search_success_for_five_rounds() {
        let payloads = [
            r#"{"jsonrpc":"2.0","id":"x","result":{"content":[],"isError":true}}"#,
            r#"{"jsonrpc":"2.0","id":"x","result":{"content":[{"type":"text","text":"not-json"}],"isError":false}}"#,
            r#"{"jsonrpc":"2.0","id":"x","error":{"code":-32000,"message":"private upstream detail"}}"#,
            r#"{"jsonrpc":"2.0","id":"x","result":null}"#,
            "not-json",
        ];

        for _ in 0..5 {
            for payload in payloads {
                assert!(
                    parse_mcp_search_response(payload, "x").is_err(),
                    "payload must not be converted into an empty successful result: {payload}"
                );
            }
        }
    }

    #[test]
    fn mcp_response_must_match_jsonrpc_version_and_request_id_for_five_rounds() {
        let valid_result = r#"{"results":[],"totalResults":0}"#;
        for _ in 0..5 {
            let valid = json!({
                "jsonrpc": "2.0",
                "id": "expected",
                "result": {
                    "content": [{"type": "text", "text": valid_result}],
                    "isError": false
                }
            })
            .to_string();
            assert!(parse_mcp_search_response(&valid, "expected").is_ok());

            for invalid in [
                valid.replace("\"id\":\"expected\"", "\"id\":\"other\""),
                valid.replace("\"jsonrpc\":\"2.0\"", "\"jsonrpc\":\"1.0\""),
                valid.replace("\"id\":\"expected\"", "\"id\":\"\""),
            ] {
                let failure = parse_mcp_search_response(&invalid, "expected")
                    .expect_err("mismatched JSON-RPC envelope must fail closed");
                assert_eq!(failure.kind, WebSearchFailureKind::Protocol);
                assert_eq!(failure.internal_reason, "websearch_mcp_invalid_envelope");
            }
        }
    }

    #[test]
    fn mcp_invalid_params_maps_to_invalid_tool_input_for_five_rounds() {
        for _ in 0..5 {
            let payload = json!({
                "jsonrpc": "2.0",
                "id": "expected",
                "error": {
                    "code": -32602,
                    "message": "private upstream invalid params detail"
                }
            })
            .to_string();
            let failure = parse_mcp_search_response(&payload, "expected")
                .expect_err("MCP invalid params must not parse as success");
            assert_eq!(failure.kind, WebSearchFailureKind::InvalidRequest);
            assert_eq!(failure.internal_reason, "websearch_mcp_invalid_tool_input");
            assert_eq!(
                websearch_tool_error_code_for_failure(&failure),
                WebSearchToolErrorCode::InvalidToolInput
            );
        }
    }

    #[test]
    fn only_recoverable_websearch_failures_emit_tool_errors_for_five_rounds() {
        let recoverable = [
            "websearch_mcp_invalid_request",
            "websearch_mcp_invalid_tool_input",
            "websearch_mcp_rate_limit",
            "websearch_mcp_timeout",
            "websearch_mcp_body_timeout",
            "websearch_mcp_body_read",
            "websearch_mcp_upstream_error",
            "websearch_mcp_rpc_error",
            "websearch_mcp_tool_error",
            "websearch_mcp_scheduler_unavailable",
            "websearch_mcp_attempt_limit",
        ];
        let hard_failures = [
            "websearch_mcp_malformed_json",
            "websearch_mcp_invalid_envelope",
            "websearch_mcp_missing_result",
            "websearch_mcp_non_utf8_response",
            "websearch_mcp_response_too_large",
            "websearch_mcp_invalid_search_result",
            "websearch_mcp_protocol_error",
        ];
        for _ in 0..5 {
            for reason in recoverable {
                let failure = WebSearchFailure::new(WebSearchFailureKind::Upstream, reason);
                assert!(
                    should_continue_after_websearch_failure(&failure),
                    "{reason}"
                );
            }
            for reason in hard_failures {
                let failure = WebSearchFailure::new(WebSearchFailureKind::Protocol, reason);
                assert!(
                    !should_continue_after_websearch_failure(&failure),
                    "{reason}"
                );
            }
        }
    }

    #[test]
    fn auxiliary_focus_provider_typed_failures_ignore_misleading_error_text_for_five_rounds() {
        let cases = [
            (
                McpCallFailureKind::Scheduler,
                "private-response contains scheduler internals",
                WebSearchFailureKind::Scheduler,
            ),
            (
                McpCallFailureKind::InvalidRequest,
                "private-response falsely says 429 timeout",
                WebSearchFailureKind::InvalidRequest,
            ),
            (
                McpCallFailureKind::RateLimit,
                "private-response falsely says 400 timeout",
                WebSearchFailureKind::RateLimit,
            ),
            (
                McpCallFailureKind::Upstream,
                "private-response falsely says 429 timeout 400",
                WebSearchFailureKind::Upstream,
            ),
            (
                McpCallFailureKind::Timeout,
                "private-response falsely says 400 and 429",
                WebSearchFailureKind::Timeout,
            ),
            (
                McpCallFailureKind::ResponseTooLarge,
                "private-response falsely says valid small body",
                WebSearchFailureKind::Protocol,
            ),
            (
                McpCallFailureKind::BodyRead,
                "private-response falsely says invalid request",
                WebSearchFailureKind::Upstream,
            ),
            (
                McpCallFailureKind::Protocol,
                "private-response contains raw search result",
                WebSearchFailureKind::Protocol,
            ),
            (
                McpCallFailureKind::AttemptLimit,
                "private-response falsely says success",
                WebSearchFailureKind::AttemptLimit,
            ),
            (
                McpCallFailureKind::AuxiliaryAttemptLimit,
                "private-response contains auxiliary budget details",
                WebSearchFailureKind::AttemptLimit,
            ),
            (
                McpCallFailureKind::AuxiliaryConcurrency,
                "private-response contains auxiliary concurrency details",
                WebSearchFailureKind::AttemptLimit,
            ),
        ];

        for _ in 0..5 {
            for (kind, message, expected) in cases {
                let error = crate::kiro::provider::KiroProvider::mcp_failure_error(kind, message);
                let failure = WebSearchFailure::from_provider_error(&error);
                assert_eq!(failure.kind, expected);
                assert!(!failure.internal_reason.contains("private-response"));
            }
        }
    }

    #[tokio::test]
    async fn public_failures_are_normalized_and_redacted_for_five_rounds() {
        let cases = [
            (
                WebSearchFailureKind::Scheduler,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                WebSearchFailureKind::InvalidRequest,
                StatusCode::BAD_REQUEST,
            ),
            (
                WebSearchFailureKind::RateLimit,
                StatusCode::TOO_MANY_REQUESTS,
            ),
            (WebSearchFailureKind::Timeout, StatusCode::GATEWAY_TIMEOUT),
            (
                WebSearchFailureKind::AttemptLimit,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (WebSearchFailureKind::Upstream, StatusCode::BAD_GATEWAY),
            (WebSearchFailureKind::Protocol, StatusCode::BAD_GATEWAY),
        ];

        for round in 0..5 {
            for (kind, expected_status) in cases {
                let outcome = WebSearchFailure::new(kind, "fixed_internal_reason")
                    .into_outcome("req_websearch_test", "err_websearch_test");
                let WebSearchOutcome::Failure { response, .. } = outcome else {
                    panic!("round {round}: failures must not become success");
                };
                assert_eq!(response.status(), expected_status, "round {round}");
                assert_eq!(
                    response
                        .headers()
                        .get("request-id")
                        .and_then(|value| value.to_str().ok()),
                    Some("req_websearch_test")
                );
                let body = to_bytes(response.into_body(), 64 * 1024)
                    .await
                    .expect("read normalized error body");
                let body = String::from_utf8(body.to_vec()).expect("utf8 error body");
                assert!(body.contains("err_websearch_test"));
                assert!(!body.contains("fixed_internal_reason"));
                assert!(!body.contains("private-response"));
            }
        }
    }

    #[test]
    fn stream_and_non_stream_success_shapes_match_anthropic_protocol_for_five_rounds() {
        for _ in 0..5 {
            let results = Some(WebSearchResults {
                results: vec![],
                total_results: Some(0),
                query: None,
                error: None,
            });
            let summary = generate_search_summary("query", &results);
            let usage = raw_websearch_usage(123, estimated_output_tokens(&summary));
            let non_stream = generate_websearch_message(
                "test-model",
                "query",
                "tool-1",
                results.clone(),
                &summary,
                usage,
            );
            assert_eq!(non_stream["type"], "message");
            assert_eq!(non_stream["role"], "assistant");
            assert_eq!(non_stream["stop_reason"], "end_turn");
            assert!(
                non_stream["content"]
                    .as_array()
                    .is_some_and(|blocks| !blocks.is_empty())
            );
            assert!(
                non_stream["usage"]["output_tokens"]
                    .as_i64()
                    .unwrap_or_default()
                    > 0
            );

            let events = generate_websearch_events(
                "test-model",
                "query",
                "tool-1",
                results,
                &summary,
                usage,
            );
            assert_eq!(
                events.first().map(|event| event.event.as_str()),
                Some("message_start")
            );
            assert_eq!(
                events.last().map(|event| event.event.as_str()),
                Some("message_stop")
            );

            let content = non_stream["content"]
                .as_array()
                .expect("non-stream content blocks");
            let decision_text = events
                .iter()
                .find(|event| event.event == "content_block_delta" && event.data["index"] == 0)
                .and_then(|event| event.data["delta"]["text"].as_str())
                .expect("stream decision text");
            assert_eq!(content[0]["text"], decision_text);

            // `server_tool_use` is the one block whose two shapes legitimately differ: the
            // non-streaming body carries the finished arguments, while the stream opens with an
            // empty `input` and streams them through `input_json_delta`.
            let streamed_decision_start = events
                .iter()
                .find(|event| event.event == "content_block_start" && event.data["index"] == 1)
                .map(|event| &event.data["content_block"])
                .expect("stream server_tool_use block");
            assert_eq!(streamed_decision_start["input"], json!({}));
            let streamed_input = events
                .iter()
                .filter(|event| event.event == "content_block_delta" && event.data["index"] == 1)
                .filter_map(|event| event.data["delta"]["partial_json"].as_str())
                .collect::<String>();
            let mut expected = content[1].clone();
            let expected_input = expected["input"].clone();
            expected["input"] = json!({});
            assert_eq!(&expected, streamed_decision_start);
            assert_eq!(
                serde_json::from_str::<Value>(&streamed_input).expect("streamed input json"),
                expected_input
            );

            let streamed_result_block = events
                .iter()
                .find(|event| event.event == "content_block_start" && event.data["index"] == 2)
                .map(|event| &event.data["content_block"])
                .expect("stream content block");
            assert_eq!(&content[2], streamed_result_block);

            let streamed_summary = events
                .iter()
                .filter(|event| event.event == "content_block_delta" && event.data["index"] == 3)
                .filter_map(|event| event.data["delta"]["text"].as_str())
                .collect::<String>();
            assert_eq!(content[3]["text"], streamed_summary);

            let final_usage = events
                .iter()
                .find(|event| event.event == "message_delta")
                .map(|event| &event.data["usage"])
                .expect("stream final usage");
            assert_eq!(&non_stream["usage"], final_usage);
        }
    }

    #[test]
    fn stream_and_non_stream_tool_error_shapes_match_anthropic_protocol_for_five_rounds() {
        for _ in 0..5 {
            let search_content = websearch_error_content(WebSearchToolErrorCode::InvalidToolInput);
            let summary = generate_websearch_tool_error_summary(
                "query",
                WebSearchToolErrorCode::InvalidToolInput,
            );
            let context = WebSearchResponseContext {
                model: "test-model",
                query: "query",
                tool_use_id: "tool-1",
                summary: &summary,
                usage: raw_websearch_usage(123, estimated_output_tokens(&summary)),
                web_search_requests: 0,
            };
            let non_stream =
                generate_websearch_message_with_content(&context, search_content.clone());
            let blocks = non_stream["content"]
                .as_array()
                .expect("tool-error content blocks");
            let server_tool = blocks
                .iter()
                .find(|block| block["type"] == "server_tool_use")
                .expect("server tool block");
            let result = blocks
                .iter()
                .find(|block| block["type"] == "web_search_tool_result")
                .expect("tool result block");
            assert_eq!(server_tool["id"], "tool-1");
            assert_eq!(result["tool_use_id"], "tool-1");
            assert_eq!(
                result["content"],
                json!({
                    "type": "web_search_tool_result_error",
                    "error_code": "invalid_tool_input"
                })
            );
            assert_eq!(non_stream["stop_reason"], "end_turn");
            assert!(
                non_stream["usage"]["output_tokens"]
                    .as_i64()
                    .unwrap_or_default()
                    > 0
            );

            let events = generate_websearch_events_with_content(&context, search_content);
            let streamed_result = events
                .iter()
                .find(|event| event.event == "content_block_start" && event.data["index"] == 2)
                .map(|event| &event.data["content_block"])
                .expect("streamed tool result block");
            assert_eq!(streamed_result, result);
            assert_eq!(
                events.last().map(|event| event.event.as_str()),
                Some("message_stop")
            );
        }
    }

    #[test]
    fn test_create_mcp_request() {
        let (tool_use_id, request) = create_mcp_request("test query");

        assert!(tool_use_id.starts_with("srvtoolu_"));
        assert_eq!(request.jsonrpc, "2.0");
        assert_eq!(request.method, "tools/call");
        assert_eq!(request.params.name, "web_search");
        assert_eq!(request.params.arguments.query, "test query");

        // 验证 ID 格式: web_search_tooluse_{22位}_{时间戳}_{8位}
        assert!(request.id.starts_with("web_search_tooluse_"));
    }

    #[test]
    fn test_mcp_request_id_format() {
        let (_, request) = create_mcp_request("test");

        // 格式: web_search_tooluse_{22位}_{毫秒时间戳}_{8位}
        let id = &request.id;
        assert!(id.starts_with("web_search_tooluse_"));

        let suffix = &id["web_search_tooluse_".len()..];
        let parts: Vec<&str> = suffix.split('_').collect();
        assert_eq!(parts.len(), 3, "应该有3个部分: 22位随机_时间戳_8位随机");

        // 第一部分: 22位大小写字母和数字
        assert_eq!(parts[0].len(), 22);
        assert!(parts[0].chars().all(|c| c.is_ascii_alphanumeric()));

        // 第二部分: 毫秒时间戳
        assert!(parts[1].parse::<i64>().is_ok());

        // 第三部分: 8位小写字母和数字
        assert_eq!(parts[2].len(), 8);
        assert!(
            parts[2]
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
    }

    #[test]
    fn test_parse_search_results() {
        let response = McpResponse {
            error: None,
            id: "test_id".to_string(),
            jsonrpc: "2.0".to_string(),
            result: Some(McpResult {
                content: vec![McpContent {
                    content_type: "text".to_string(),
                    text: r#"{"results":[{"title":"Test","url":"https://example.com","snippet":"Test snippet"}],"totalResults":1}"#.to_string(),
                }],
                is_error: false,
            }),
        };

        let results = parse_search_results(&response);
        assert!(results.is_some());
        let results = results.unwrap();
        assert_eq!(results.results.len(), 1);
        assert_eq!(results.results[0].title, "Test");
    }

    #[test]
    fn test_generate_search_summary() {
        let results = WebSearchResults {
            results: vec![WebSearchResult {
                title: "Test Result".to_string(),
                url: "https://example.com".to_string(),
                snippet: Some("This is a test snippet".to_string()),
                encrypted_content: None,
                encrypted_index: None,
                published_date: None,
                id: None,
                domain: None,
                max_verbatim_word_limit: None,
                public_domain: None,
            }],
            total_results: Some(1),
            query: Some("test".to_string()),
            error: None,
        };

        let summary = generate_search_summary("test", &Some(results));

        assert!(summary.contains("Test Result"));
        assert!(summary.contains("https://example.com"));
        assert!(summary.contains("This is a test snippet"));
    }

    #[test]
    fn websearch_usage_mapper_result_is_used_for_start_delta_and_non_stream() {
        // 路由整形后的 usage（input 压到上限、output 放大）必须同时出现在 message_start、
        // message_delta 和非流式响应体里；不传 mapper 时保持原始估算。
        let summary = generate_search_summary("query", &None);
        let raw_output = estimated_output_tokens(&summary);
        let mapper = |raw: super::super::cache::CacheUsage| super::super::cache::CacheUsage {
            input_tokens: 321,
            total_input_tokens: 321,
            output_tokens: raw.output_tokens * 2,
            ..raw
        };
        let mapped = map_websearch_usage(Some(&mapper), 40_000, raw_output);
        assert_eq!(mapped.input_tokens, 321);
        assert_eq!(mapped.output_tokens, raw_output * 2);
        assert_eq!(
            map_websearch_usage(None, 40_000, raw_output),
            raw_websearch_usage(40_000, raw_output)
        );

        let events = generate_websearch_events("m", "query", "tool-1", None, &summary, mapped);
        let start = &events
            .iter()
            .find(|event| event.event == "message_start")
            .expect("message_start")
            .data["message"]["usage"];
        assert_eq!(start["input_tokens"], 321);
        assert_eq!(start["output_tokens"], 0);
        let delta = &events
            .iter()
            .find(|event| event.event == "message_delta")
            .expect("message_delta")
            .data["usage"];
        assert_eq!(delta["input_tokens"], 321);
        assert_eq!(delta["output_tokens"], raw_output * 2);
        let non_stream = generate_websearch_message("m", "query", "tool-1", None, &summary, mapped);
        assert_eq!(&non_stream["usage"], delta);
    }

    #[test]
    fn test_websearch_usage_is_sub2api_compatible() {
        let summary = generate_search_summary("test query", &None);
        let events = generate_websearch_events(
            "test-model",
            "test query",
            "tool-1",
            None,
            &summary,
            raw_websearch_usage(1234, estimated_output_tokens(&summary)),
        );

        let message_start = events
            .iter()
            .find(|event| event.event == "message_start")
            .expect("message_start should exist");
        let start_usage = &message_start.data["message"]["usage"];
        assert_eq!(start_usage["input_tokens"], 1234);
        assert_eq!(start_usage["output_tokens"], 0);
        assert_eq!(start_usage["cache_creation_input_tokens"], 0);
        assert_eq!(start_usage["cache_read_input_tokens"], 0);
        assert!(start_usage.get("server_tool_use").is_none());
        assert!(start_usage.get("cache_creation_5m_input_tokens").is_none());
        assert!(start_usage.get("cache_creation_1h_input_tokens").is_none());

        let message_delta = events
            .iter()
            .find(|event| event.event == "message_delta")
            .expect("message_delta should exist");
        let final_usage = &message_delta.data["usage"];
        assert_eq!(final_usage["input_tokens"], 1234);
        assert!(final_usage["output_tokens"].as_i64().unwrap_or_default() > 0);
        assert_eq!(final_usage["cache_creation_input_tokens"], 0);
        assert_eq!(final_usage["cache_read_input_tokens"], 0);
        // The search counter is appended after shaping, on the final usage only.
        assert_eq!(final_usage["server_tool_use"]["web_search_requests"], 1);
        assert!(final_usage.get("cache_creation_5m_input_tokens").is_none());
        assert!(final_usage.get("cache_creation_1h_input_tokens").is_none());
    }
}
