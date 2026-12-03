//! 管理端"注入预览"：按给定的路由和请求条件构造一个合成请求，走和真实请求相同的注入与
//! 上游 转换代码，返回每个注入项的结果和发给上游的完整文本。不访问上游，不写缓存或 usage。

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::config::prompt_injection::BlockReason;
use crate::config::{InjectionId, ResolvedInjections};
use crate::gateway::route_context::RequestRuntimeConfig;

use crate::common::contracts::preview::{
    PreviewLanguage, PreviewThinking, PreviewToolChoice, PromptInjectionPreviewInput,
};
use crate::common::serde_defaults::default_true;

fn default_model() -> String {
    "claude-sonnet-4-5".to_string()
}

/// 管理端会把它和 `draft` 平铺在同一个对象里（`#[serde(flatten)]`），所以这里不能拒绝未知字段。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PromptInjectionPreviewRequest {
    /// 路由前缀，例如 `/cc`、`/v1`、`/dfcache/team`。
    pub route: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_true")]
    pub with_system: bool,
    #[serde(default = "default_true")]
    pub with_write_edit: bool,
    #[serde(default)]
    pub disable_parallel_tool_use: bool,
    #[serde(default = "default_tool_choice")]
    pub tool_choice: PreviewToolChoice,
    #[serde(default = "default_thinking")]
    pub thinking: PreviewThinking,
    #[serde(default = "default_language")]
    pub language: PreviewLanguage,
    #[serde(default)]
    pub stream: bool,
}

fn default_tool_choice() -> PreviewToolChoice {
    PreviewToolChoice::Auto
}
fn default_thinking() -> PreviewThinking {
    PreviewThinking::Off
}
fn default_language() -> PreviewLanguage {
    PreviewLanguage::None
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewItem {
    pub id: InjectionId,
    /// `applied`：已注入；`not_triggered`：允许但这个请求不满足触发条件；`blocked`：开关或模式不允许。
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<BlockReason>,
    /// 决定开关的路由前缀；为空表示来自全局默认。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewFeatures {
    pub thinking_model_name: bool,
    pub thinking_trigger: crate::config::ThinkingTriggerMode,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PromptInjectionPreviewResponse {
    pub endpoint: String,
    pub items: Vec<PreviewItem>,
    pub features: PreviewFeatures,
    /// 账号：发往外部上游的 system（Anthropic 格式）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_system: Option<Vec<String>>,
}

fn preview_input(req: &PromptInjectionPreviewRequest) -> PromptInjectionPreviewInput {
    PromptInjectionPreviewInput {
        model: req.model.clone(),
        with_system: req.with_system,
        with_write_edit: req.with_write_edit,
        disable_parallel_tool_use: req.disable_parallel_tool_use,
        tool_choice: req.tool_choice,
        thinking: req.thinking,
        language: req.language,
        stream: req.stream,
    }
}

#[cfg(test)]
pub(crate) fn preview_payload(
    req: &PromptInjectionPreviewRequest,
) -> crate::platform::claude::types::MessagesRequest {
    crate::platform::claude::features::preview::preview_payload(&preview_input(req))
}

fn normalize_route(route: &str) -> Result<String, String> {
    crate::config::normalize_reported_usage_path_prefix(route)
        .filter(|route| route != "/")
        .ok_or_else(|| format!("无效的路由：{route}"))
}

/// 路由对应的生成入口；保留 `/v1` 作为根路由的历史别名。
fn messages_endpoint(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    route: &str,
) -> Result<String, String> {
    let path = adapter
        .ingress()
        .ingress_routes()
        .iter()
        .find(|ingress| ingress.action == crate::platform::ingress::IngressAction::Generate)
        .map(|ingress| ingress.path)
        .ok_or_else(|| "当前平台未声明生成入口".to_string())?;
    Ok(if route == "/v1" {
        path.to_string()
    } else {
        format!("{route}{path}")
    })
}

fn item_statuses(injections: &ResolvedInjections, applied: &[String]) -> Vec<PreviewItem> {
    injections
        .items()
        .iter()
        .map(|item| PreviewItem {
            id: item.id,
            status: if applied
                .iter()
                .any(|applied_id| applied_id == item.id.as_str())
            {
                "applied"
            } else if item.allowed {
                "not_triggered"
            } else {
                "blocked"
            },
            blocked: item.blocked,
            source: item.source.clone(),
        })
        .collect()
}

/// 运行预览。`config` 可以是还没保存的草稿。
pub(crate) fn preview_prompt_injection(
    config: &Config,
    req: PromptInjectionPreviewRequest,
) -> Result<PromptInjectionPreviewResponse, String> {
    let route = normalize_route(&req.route)?;
    let adapter = crate::platform::adapter(crate::platform::Platform::Claude);
    let endpoint = messages_endpoint(adapter, &route)?;
    let mut runtime_config = RequestRuntimeConfig::from_config(config);
    runtime_config.prompt_injection = config.prompt_injection.clone().normalized();
    runtime_config.route_features = config.route_features.clone().normalized();
    let features = runtime_config.route_features_for(&endpoint);
    let preview_features = PreviewFeatures {
        thinking_model_name: features.thinking_model_name,
        thinking_trigger: features.thinking_trigger,
    };
    let injections = runtime_config.injections_for(&endpoint);
    let preview = adapter
        .route_features()
        .preview(&preview_input(&req), &injections);
    Ok(PromptInjectionPreviewResponse {
        endpoint,
        items: item_statuses(&injections, &preview.applied),
        features: preview_features,
        external_system: preview.external_system,
    })
}
