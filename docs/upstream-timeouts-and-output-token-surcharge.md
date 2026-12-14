# 请求首内容期限与上游拒绝附加输出 Token

`inferenceFirstOutputTimeoutSecs` 是整个请求的首内容总期限，默认 `0`（关闭）。从请求入口开始计时，账号排队、等待响应头、本地重试、外部池切换与本地救援共用同一个截止时间。`streamFirstOutputTimeoutSecs` 仍是单次上游返回响应头后的首内容限制；单次限制可以提前触发重试，但不得延长总期限。

只有实际文本、思考或工具调用结束首内容等待。`message_start`、`ping`、空文本块及无内容的原生助手事件均不能结束等待。实际内容开始后仍按已有空闲限制、总响应时长限制处理。若接入网关另有首内容超时，应把本项设得更短，给响应传递留出余量；例如接入网关 120 秒，本项可设为 90 秒。

定时器触发是本地处理错误，不是上游明确返回的风控证据。尚未发送响应时返回 HTTP 504；已发送 SSE 时发送 `error` 事件，包含 `error.status=504`、`source=local`、`local_timeout` 标签以及明确代码 `upstream_first_output_timeout`、`upstream_idle_timeout` 或 `upstream_response_timeout`。这些字段也保留在 OpenAI Chat Completions / Responses 错误中。超时本身不会触发上游拒绝附加计费。

外部池已经返回成功的 SSE 响应头后，若读取响应体发生真实连接错误，Kiro 先记录 `StreamError`、原始传输诊断和已交付内容的用量，再以一个 SSE `error` 事件结束，包含 `error.status=503`、`code=upstream_stream_read_error`、`source=local` 和 `local_transport_error` 标签。它不会发送成功终态、重放已交付内容或因这个本地错误追加拒绝费用。若上游的错误或完成终态已经交付，则只补充内部传输诊断，不再发送第二个终态；先前上游拒绝、原始错误与独立费用事实继续保留。非 SSE 响应、原始 HTTP 错误状态和明确的 504 超时语义不变。

附加输出 Token 由 `requestScreening.sessionProtection.handlingFee` 独立控制，默认关闭且数值为零。`chargeableReasons` 默认只包含上游 `content_filtered` 和 `cyber`，另可选择本地规则、模型审核或已封控会话的最终拒绝。服务只接受自身筛查决定或可信上游拒绝，具体条件见[风险拒绝附加用量](upstream-refusal-protection.md#风险拒绝附加用量)。

可选择 `mode=usd` 与 `amountUsd`，按最终输出模型的每输出 Token 价格向上取整；或选择 `mode=output_tokens` 与 `outputTokens`。找不到有效输出价格、数值溢出时不追加费用。一次请求只结算一次，内部重试和重复元数据不会叠加。

启用并匹配后，Kiro 通过普通 Messages 回复和标准 `usage.output_tokens` 返回可计费的拒绝结果。正文说明拒绝原因。流式、非流式以及兼容端点的输出用量保持一致，接入方使用其已有标准用量结算即可。已交付的有效内容保留，未完成的工具 JSON 不得伪造成可执行工具。

内部用量与原始上游计量分开留存。`upstreamTokenSurcharge` 记录原输出量、附加量、计费输出量、命中标识、价格模型和换算依据；原始上游 token、计量值、拒绝及错误状态保持独立证据。启用该收费选项不会自动打开账号禁用或会话封禁选项；这几项仍各自独立。

关闭收费或金额/附加 Token 为零时保留原响应行为，也不会因为收费选项额外要求会话保护存储。

`sessionProtection.nonRetryableUpstreamRefusal` 默认 `false`。开启后，上游明确拒绝且本次被保护策略停止时，以及已封禁会话的后续 `local_session_blocked` 请求，返回 HTTP / SSE `400` 和 `error.status=400`，携带 `policy:non_retryable_request`，减少聚合网关把拒绝误当成 403 账号权限错误而换号。已封禁会话再次被直接拒绝时，若显式勾选 `existing_session_hold` 且附加费用结算成功，返回带用量的 HTTP 200 拒答消息。未收费且关闭不可重试选项时沿用 HTTP 403。初次本地规则拦截、普通上游错误和其他本地错误不改变状态。它不改变账号禁用或会话封禁选项；缺少显式会话时也不冒称已经封禁整段会话。调用方自行硬重试新请求仍无法由状态码强制阻止。启用附加输出 Token 时，已匹配的首次上游计费拒绝仍使用普通消息和标准用量。

`sessionProtection.nonRetryableLocalInterception` 为独立的本地拦截响应选项，默认 `false`。开启时，未收费的初次本地内容规则、独立推理提取或模型审核拦截返回 HTTP `400`、`error.status=400` 及 `x-should-retry: false`，保留 `local_screening_rule_blocked` / `local_reasoning_extraction_blocked`、`source=local`、规则 ID 和各项标签。它不改变拦截判定，也不启用账号禁用、会话封禁或额外计费；独立于保护总开关，不要求显式会话 ID。客户端使用流式请求时，仍在发送首个 SSE 响应头之前以普通 HTTP 错误结束。关闭时沿用原 HTTP `403`。这个选项与上游拒绝的不可重试选项分别控制；不能承诺强制停止所有第三方自行重试。

明确的 `model_access_restricted` 错误或完整模型权限拒绝提示，在没有非空拒答类别时，只由 `blockModelAccessRestrictedSession` 决定是否封禁会话；同时存在 `stopReason=CONTENT_FILTERED` 也不绕过该独立选项。真实 `CYBER`、其他非空拒答类别和其他内容过滤保持原有内容封禁判断。账号禁用、显式 `upstreamErrorMarkers` 会话封禁和附加输出用量选项仍各自独立。

外部上游在真实错误对象中同时返回 `type=content_filtered` 和 `code=session_cannot_continue` 时，Kiro 保留“上游拒绝此会话”的具体原因，公开返回 `invalid_request_error`、`code=session_cannot_continue`、`source=upstream` 和 `error.status=400`。尚未提交响应时使用 HTTP 400；已经提交 SSE 时只发送一个明确错误终态。此类已被上游明确拒绝的本次请求不再跨池重放或转到本地救援；这项错误传播独立于本地筛查、会话保护和附加用量开关，不会因此写入本地会话封禁或禁用账号。原始上游 HTTP 状态（例如 200）、原始错误与派生的公开 400 分别记录，不能把派生状态当成上游原始状态。

上述识别只读取真实上游错误对象中的精确字段组合，不按助手正文、工具结果、引用内容或宽泛关键词判断。其他错误保留既有分类。此类上游拒绝的附加用量由原始上游错误字段和收费原因白名单独立决定；不会把公开错误投影重新送入计费匹配，也不会仅因这个字段组合自动收费。收费关闭、数值为零或原始标识不匹配时，保持普通明确错误响应。

OpenAI Chat Completions 流遵循原 `stream_options.include_usage` 约定，只有请求用量的调用方才会收到流末尾的 `usage`；接入该端点并按流用量结算时应启用该选项。Messages 和 Responses 没有这一额外条件。

旧聚合网关可能在 SSE 中忽略 `error.status`，把 `permission_error` 再归为 403；这类已提交流无法靠 Kiro 的 HTTP 状态回溯改写。`nonRetryableUpstreamRefusal` 对尚未提交响应的明确拒绝提供 HTTP 400；它不能保证第三方旧 SSE 解析器停止换号。发现的 5 次同内容跨账号调用均为非流式、6 秒内拒绝，本项能覆盖这批实际链路；不能据此声称所有流式接入都已修复。


## Tool output filtering and local retry admission

When the upstream sends only tools that this request does not permit, the final output filters can remove every tool call. The gateway now checks the delivered response after all text, thinking and tool filters have flushed. With no delivered answer and no permitted or pending tool call, this becomes `local_tool_output_filtered`, a local output protocol error with HTTP 502 before response commitment or an explicit SSE error afterwards. It is separate from content refusal and account access restrictions; it does not disable accounts or mark their models unavailable.

The existing `filtered_output` policy controls retries. This correction permits at most one retry, respects the shared inference attempt budget and the configured requirement to use a different credential, and preserves raw usage/metering from failed attempts as diagnostic snapshots. Delivered content is never replayed; text, visible thinking and permitted tools continue normally. A request containing only forbidden output cannot be converted into an empty success by `return_empty`.

The shared dispatch deadline bounds additional capacity waiting. Once it expires, a ready credential can still take an already permitted retry immediately; capacity waits fail immediately. A slow upstream timeout no longer lowers `localRetryHandoffAfterFailures` from its configured threshold. Physical send limits, the independent first-output deadline and account constraints still apply. This is a change to retry admission, not a conversion of the wall-clock deadline to accumulated queue time.
