//! 模型解析结论的类型。解析本身在 `catalog.rs` 的 `resolve_model_for_platform`：平台清单放行，再过全局显式映射。

pub use crate::common::contracts::models::ModelResolution;
#[cfg(test)]
pub use crate::common::contracts::models::ModelResolutionSource;
