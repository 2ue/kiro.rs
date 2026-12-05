# 请求首内容期限与上游拒绝附加输出 Token

`inferenceFirstOutputTimeoutSecs` 是整个请求的首内容总期限，默认 `0`（关闭）。从请求入口开始计时，账号排队、等待响应头、本地重试、外部池切换与本地救援共用同一个截止时间。`streamFirstOutputTimeoutSecs` 仍是单次上游返回响应头后的首内容限制；单次限制可以提前触发重试，但不得延长总期限。

只有实际文本、思考或工具调用结束首内容等待。`message_start`、`ping`、空文本块及无内容的原生助手事件均不能结束等待。实际内容开始后仍按已有空闲限制、总响应时长限制处理。若接入网关另有首内容超时，应把本项设得更短，给响应传递留出余量；例如接入网关 120 秒，本项可设为 90 秒。

定时器触发是本地处理错误，不是上游明确返回的风控证据。尚未发送响应时返回 HTTP 504；已发送 SSE 时发送 `error` 事件，包含 `error.status=504`、`source=local`、`local_timeout` 标签以及明确代码 `upstream_first_output_timeout`、`upstream_idle_timeout` 或 `upstream_response_timeout`。这些字段也保留在 OpenAI Chat Completions / Responses 错误中。超时本身不会触发上游拒绝附加计费。

附加输出 Token 由 `requestScreening.sessionProtection.handlingFee` 独立控制，默认关闭且数值为零。匹配标识沿用 `upstreamErrorMarkers`，管理页一行一项。仅可信上游错误字段和拒绝元数据可触发；用户、工具、普通模型文本以及 `source=local` 错误不能触发。

可选择 `mode=usd` 与 `amountUsd`，按最终输出模型的每输出 Token 价格向上取整；或选择 `mode=output_tokens` 与 `outputTokens`。找不到有效输出价格、数值溢出时不追加费用。一次请求只结算一次，内部重试和重复元数据不会叠加。

启用并匹配后，Kiro 通过普通 Messages 回复和标准 `usage.output_tokens` 返回可计费的拒绝结果；正文明确写出上游拒绝原因，不写附加金额。流式、非流式以及兼容端点的输出用量保持一致，接入方使用其已有标准用量结算即可，不需要独立账单回执适配。已交付的有效内容保留；未完成的工具 JSON 不得伪造成可执行工具。

内部用量与原始上游计量分开留存。`upstreamTokenSurcharge` 记录原输出量、附加量、计费输出量、命中标识、价格模型和换算依据；原始上游 token、计量值、拒绝及错误状态保持独立证据。启用该收费选项不会自动打开账号禁用或会话封禁选项；这几项仍各自独立。

关闭收费或金额/附加 Token 为零时保留原响应行为，也不会因为收费选项额外要求会话保护存储。

`sessionProtection.nonRetryableUpstreamRefusal` 默认 `false`，只在上游明确拒绝且本次被保护策略停止时，可将请求级拒绝标为 HTTP / SSE `400`，携带 `policy:non_retryable_request`，防止把内容拒绝误当成 403 账号权限错误而换号。它不改变账号禁用或会话封禁选项；缺少显式会话时也不冒称已经封禁整段会话。调用方自行硬重试新请求仍无法由状态码强制阻止。启用附加输出 Token 时，已匹配的计费拒绝仍使用普通消息和标准用量。

OpenAI Chat Completions 流遵循原 `stream_options.include_usage` 约定，只有请求用量的调用方才会收到流末尾的 `usage`；接入该端点并按流用量结算时应启用该选项。Messages 和 Responses 没有这一额外条件。

旧聚合网关可能在 SSE 中忽略 `error.status`，把 `permission_error` 再归为 403；这类已提交流无法靠 Kiro 的 HTTP 状态回溯改写。`nonRetryableUpstreamRefusal` 对尚未提交响应的明确拒绝提供 HTTP 400；它不能保证第三方旧 SSE 解析器停止换号。发现的 5 次同内容跨账号调用均为非流式、6 秒内拒绝，本项能覆盖这批实际链路；不能据此声称所有流式接入都已修复。
