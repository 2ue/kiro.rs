//! Anthropic API 兼容服务模块
//!
//! 提供与 Anthropic Claude API 兼容的 HTTP 服务端点。
//!
//! # 支持的端点
//!
//! ## 标准端点 (/v1)
//! - `GET /v1/models` - 获取可用模型列表
//! - `POST /v1/messages` - 创建消息（对话）
//! - `POST /v1/messages/count_tokens` - 计算 token 数量
//! - `POST /v1/chat/completions` - OpenAI Chat Completions 兼容接口（各前缀下同名路径同样可用）
//! - `POST /v1/responses` - OpenAI Responses 兼容接口（各前缀下同名路径同样可用）
//!
//! ## 内置端点 (/na/v1)
//! - `GET /na/v1/models` - 获取可用模型列表
//! - `POST /na/v1/messages` - 创建消息（策略由运行配置决定）
//! - `POST /na/v1/messages/count_tokens` - 计算 token 数量
//!
//! ## 内置端点 (/ha/v1)
//! - `GET /ha/v1/models` - 获取可用模型列表
//! - `POST /ha/v1/messages` - 创建消息（策略由运行配置决定）
//! - `POST /ha/v1/messages/count_tokens` - 计算 token 数量
//!
//! ## Claude Code 兼容端点 (/cc/v1)
//! - `GET /cc/v1/models` - 获取可用模型列表
//! - `POST /cc/v1/messages` - 创建消息（实时流式返回，最终 message_delta.usage 修正用量）
//! - `POST /cc/v1/messages/count_tokens` - 计算 token 数量
//!
//! # 使用示例
//! ```rust,ignore
//! use kiro_rs::anthropic;
//!
//! let app = anthropic::create_router("your-api-key");
//! let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await?;
//! axum::serve(listener, app).await?;
//! ```

mod anthropic_tools;
pub(crate) mod body_capabilities;
pub(crate) mod body_processing;
pub(crate) mod bounded_shaping;
pub(crate) mod cache;
pub(crate) mod code_execution;
pub(crate) mod code_image;
mod control_block_cleaner;
pub(crate) mod converter;
mod empty_turn_nudge;
pub(crate) mod empty_turn_policy;
pub(crate) mod envelope;
pub(crate) mod files;
pub(crate) mod forced_backoff;
pub(crate) mod forced_dispatch;
pub(crate) mod forced_model;
pub(crate) mod forced_summary;
mod handlers;
pub(crate) mod handling_fee;
pub(crate) mod handling_fee_delivery;
mod identity_guard;
pub(crate) mod image_resize;
pub(crate) mod inference_attempt_budget;
pub(crate) mod integer_output;
pub(crate) mod integer_style;
mod interleaved_thinking;
pub(crate) mod kiro_plus_shaping;
pub(crate) mod knowledge_answer;
pub(crate) mod language_preference;
mod middleware;
pub(crate) mod model_capabilities;
mod moderation_pipeline;
pub(crate) mod official_fields;
mod openai;
pub(crate) mod payload_guard;
pub(crate) mod payload_guard_runtime;
pub(crate) mod pool_screening;
pub(crate) mod pricing;
pub(crate) mod prompt_cache;
pub(crate) mod prompt_cache_creation_control;
pub(crate) mod prompt_injection;
mod reasoning_guard;
pub(crate) mod request_admission;
pub(crate) mod request_body;
pub(crate) mod request_capture;
pub(crate) mod request_facts;
pub mod request_key_limits;
pub(crate) mod request_screening;
pub(crate) mod request_shaping;
pub(crate) mod response_delivery;
pub(crate) mod risk_error;
mod router;
mod screening_context;
mod screening_identity;
mod screening_input;
mod screening_sequence;
pub(crate) mod session_protection;
pub(crate) mod signature;
mod stop_sequence;
mod stream;
mod structured_output;
pub(crate) mod thinking_display;
pub(crate) mod third_party_moderation;
pub(crate) mod tool_format_debug;
mod tool_name_restore;
pub(crate) mod tool_schema_keys;
pub(crate) mod tool_use_policy;
pub(crate) mod transcript_sanitizer;
pub mod types;
pub(crate) mod upstream_timeout;
pub(crate) mod usage;
mod websearch;

pub(crate) use handlers::{
    PromptInjectionPreviewRequest, PromptInjectionPreviewResponse, preview_prompt_injection,
};
pub use router::{AnthropicRouterConfig, AnthropicRouterDependencies, create_router_with_provider};

pub(crate) mod thinking_policy;
