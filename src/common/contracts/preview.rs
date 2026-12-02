//! 注入预览使用的纯请求值；路由与配置解析由调用方完成。

use serde::Deserialize;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PreviewToolChoice {
    Auto,
    Any,
    Tool,
    None,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PreviewThinking {
    Off,
    Enabled,
    Adaptive,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PreviewLanguage {
    /// 请求里没有可识别的语言信号。
    None,
    /// 客户端在 system 里声明了语言（例如 Claude Code 的 language 设置）。
    Declared,
}

#[derive(Debug, Clone)]
pub(crate) struct PromptInjectionPreviewInput {
    pub model: String,
    pub with_system: bool,
    pub with_write_edit: bool,
    pub disable_parallel_tool_use: bool,
    pub tool_choice: PreviewToolChoice,
    pub thinking: PreviewThinking,
    pub language: PreviewLanguage,
    pub stream: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PromptInjectionPreviewResult {
    pub(crate) applied: Vec<String>,
    pub(crate) external_system: Option<Vec<String>>,
}
