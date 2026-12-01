//! 重构过渡层：配置已迁到 `crate::config`（docs/platform-refactor/05-第一期实施步骤.md R1），
//! 这里的重导出在 R8 删除。

pub mod model_processing;
pub mod model_support;

pub(crate) use crate::config;
#[cfg(test)]
pub(crate) use crate::config::prefix_tool_plus as prefix_tool_plus_policy;
pub(crate) use crate::config::prompt_injection;
pub(crate) use crate::config::routes;
pub(crate) use crate::config::runtime;
