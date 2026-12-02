//! 响应模型处理的旧路径桥；协议实现由平台注册表提供。

use bytes::Bytes;
use serde_json::Value;

#[cfg(test)]
pub(crate) use crate::common::contracts::response::SseModelRewrite;
use crate::platform::{Platform, adapter};

#[cfg(test)]
pub(crate) fn process_sse_event_model(event: &[u8], client_model: Option<&str>) -> SseModelRewrite {
    adapter(Platform::Claude)
        .response_model_rewriter()
        .rewrite_event(event, client_model)
}

pub(crate) fn body_declared_model(value: &Value) -> Option<String> {
    adapter(Platform::Claude)
        .response_model_rewriter()
        .declared_model(value)
}

pub(crate) fn rewrite_body_model(body: Bytes, client_model: &str) -> Bytes {
    adapter(Platform::Claude)
        .response_model_rewriter()
        .rewrite_body(body, client_model)
}
