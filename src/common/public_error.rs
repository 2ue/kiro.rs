//! 对外错误文案和纯值格式。

// ============ 对外错误文案（唯一来源） ============
//
// 所有返回给调用方的错误文案都在这里定义，不做成配置，只用英文。每条都说清楚三件事：发生了什么、
// 是不是调用方要处理、能不能直接重试。文案不提及内部组件、账号、渠道或服务链路；排查编号
// 由 `public_message_with_error_id` 统一附在末尾。对外说明见 docs/errors.md。

/// 临时失败（网络、超时、连接中断），重试通常能成功。
pub(crate) const PUBLIC_TEMPORARY_FAILURE_MESSAGE: &str =
    "The model service did not respond in time. Please try again.";
/// 请求已发出但没有完成，原因不属于调用方。
pub(crate) const PUBLIC_PROCESSING_FAILED_MESSAGE: &str =
    "The request could not be completed. Please try again.";
/// 空回：模型这次没有返回任何内容，已自动重试仍失败。

/// 输出过程中连接中断（已有部分内容）。

/// 当前没有空闲的处理容量。
pub(crate) const PUBLIC_ACCOUNT_UNAVAILABLE_MESSAGE: &str =
    "The service is busy right now. Please try again shortly.";
/// 服务刚启动或正在准备，暂时无法开始处理。
pub(crate) const PUBLIC_PROVIDER_NOT_READY_MESSAGE: &str =
    "The service is starting up. Please try again shortly.";
/// 请求的模型在这个接口不可用。
pub(crate) const PUBLIC_MODEL_UNAVAILABLE_MESSAGE: &str =
    "The requested model is not available on this endpoint. Please choose another model.";
/// 请求体格式不被接受，需要调用方调整。
pub(crate) const PUBLIC_INVALID_REQUEST_MESSAGE: &str = "The request could not be processed. Please check the message history, tool results, files, or images and try again.";
/// 单张图片过大。
pub(crate) const PUBLIC_IMAGE_TOO_LARGE_MESSAGE: &str =
    "One or more images exceed the 5 MB size limit. Please resize or remove them and try again.";
/// 图片数量过多。

/// 图片格式不支持。

/// 联网搜索工具失败。

/// 请求频率过高。
pub(crate) const PUBLIC_RATE_LIMIT_MESSAGE: &str =
    "Too many requests right now. Please try again shortly.";

/// 文案末尾附上请求编号（英文），便于反馈问题时定位日志。
pub(crate) fn public_message_with_error_id(message: &str, error_id: &str) -> String {
    format!("{message} (request-id: {error_id})")
}

pub(crate) fn public_rate_limit_message(retry_after_secs: Option<u64>) -> String {
    match retry_after_secs {
        Some(seconds) if seconds > 0 => format!(
            "Too many requests right now. Please try again in {seconds} second{}.",
            if seconds == 1 { "" } else { "s" }
        ),
        _ => PUBLIC_RATE_LIMIT_MESSAGE.to_string(),
    }
}
