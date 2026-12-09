# 错误说明

接口出错时返回 Anthropic 兼容的错误结构：

```json
{
  "type": "error",
  "error": {
    "type": "api_error",
    "message": "The request could not be completed. Please try again. (request-id: req_01...)"
  },
  "request_id": "req_01..."
}
```

- `message` 只用英文，末尾的 `(request-id: ...)` 是排查编号，与响应体 `request_id` 字段、`request-id` 响应头一致，反馈问题时附上即可。
- 未开始下发响应的失败使用对应的 HTTP 错误状态。没有交付有效输出且独立附加费用关闭时，交付计费为零；上游实际消耗另行保留。
- 唯一的例外：流式响应已经开始输出内容之后才中断。此时状态码已经是 200，错误会以流里的 `event: error` 事件结束；这类请求在中断前确实收到过内容。

响应头 `x-should-retry: false` 表示原样重试不会成功，需要先调整请求。

## 本地参数错误

合法 JSON 中缺少必需字段或字段类型不正确，使用 `invalid_request_error` / HTTP 400，具体说明缺失字段或预期类型。例如缺少 `messages` 时为 ``Invalid request body: missing field `messages` ...``；空数组为 `messages: at least one message is required`。JSON 截断、尾部垃圾或根不是对象时，单独说明 JSON 格式错误。

用量日志保留 `request_rejection` 本地来源，以及阶段、`entryReason` 等分类；主错误摘要和公开错误字段保存已经返回给调用方的具体原因。缺少消息不会补造消息或发送上游。思考预算和缺少 `max_tokens` 的兼容处理仍取决于现有配置，能够修复的输入继续走原兼容路径。

消息数组存在但没有任何 `user` 轮次时，返回 `messages: at least one user message is required`，转换日志分类为 `missing_user_message`；例如仅有 assistant prefill 的请求。它与字段缺失、空数组分开记录，不补造用户轮次、不发送上游，已有 user 后跟 assistant prefill 的处理保持原样。

`output_config.effort` 的兼容统一放在“思考与显示策略 → 输入参数兼容”：“兼容处理”按未指定处理 none/空串/未知字符串并修正大小写，“不做 effort 容错”关闭这三项修复。已有 effort 细项组合显示为“自定义”并保留。后端继续复用 `localRequestCompat` 的同一组字段，不新增另一套开关；思考计算默认值为“保留请求”时也生效。合法的 low/medium/high/xhigh/max 和未传值保持原意；删除非法字符串后走原来的无显式 effort 路径，不统一硬填某个档位，也不删除同级 format 或整个 output_config 容器。关闭对应兼容开关时不修复该值，跟随请求时仍返回具体参数错误；强制策略继续优先。思考计算强制策略、路由/模型规则、展示和预算默认值保持原优先级。

上游 `REQUEST_BODY_INVALID` 是独立的上游参数拒绝。除非上游明确指出字段，不能将它解释成已经确认缺少 `messages`。

## 首个工具参数与失败结算

实际 Qwen 的非 strict 工具首输出在校验 JSON 前可以暂缓工具开始事件，以保留现有的首输出前重试机会。缓冲最多 1 MiB，并受请求开始后 30 秒的独立绝对时限约束；慢响应头和前面的重试不会重新起计。达到任一上限便恢复普通流式输出，不截断或取消参数。

失败结算依据已经交付的内容。上游同一数据块中的工具若被后续政策拒绝整体丢弃，不作为已交付工具收费；此前确实交付的部分文本、思考或完整工具仍按交付量结算。终态 SSE usage 与内部账单使用相同的交付快照，上游原始 usage 单独保留。独立附加费用开关继续遵循原配置。

## 错误一览

| 状态码 | type | message | 原因 | 调用方怎么做 |
|---|---|---|---|---|
| 502（可调整为 503 / 529） | api_error（529 时为 overloaded_error） | The model returned an empty response. Please try again. | 模型返回成功但整条回复没有任何文字、思考或工具调用；服务端已自动换线路重试 | 重新发送请求；频繁出现时稍等再试 |
| 502 | api_error | The request could not be completed. Please try again. | 请求已发出但没有正常完成 | 稍后重试 |
| 503 / 504 / 529 | api_error / overloaded_error | The model service did not respond in time. Please try again. | 网络超时、连接中断或服务繁忙 | 稍后重试 |
| 200（流内 error 事件） | overloaded_error | The response was interrupted before it finished. Please try again. | 已经输出部分内容后连接中断 | 重新发送请求；客户端（如 Claude Code）通常会自动重试 |
| 429 | rate_limit_error | Too many requests right now. Please try again shortly. / Too many requests right now. Please try again in N seconds. | 请求频率过高或处理容量暂时用满 | 按提示的秒数后重试 |
| 503 | api_error | The service is starting up. Please try again shortly. | 服务刚启动或正在切换 | 稍后重试 |
| 400 | invalid_request_error | The request could not be processed. Please check the message history, tool results, files, or images and try again. | 请求结构不被接受 | 检查历史消息、工具结果或附件；原样重试不会成功 |
| 400 | invalid_request_error | `prompt is too long: ...` | 输入超过长度上限 | 压缩上下文（如 `/compact`）或新开对话。此文案保持英文，Claude Code 依赖它自动压缩。强制模型收敛路由默认不带 token 数字（`forcedModelMapping.contextBackoff.tooLongResponse`） |
| 400 | invalid_request_error | One or more images exceed the 5 MB size limit. Please resize or remove them and try again. | 单张图片过大 | 压缩或移除图片 |
| 400 | invalid_request_error | The request contains more than 100 images. Please send fewer images and try again. | 图片数量过多 | 减少图片数量 |
| 400 | invalid_request_error | An image format is not supported. Please convert it to PNG, JPEG, GIF, or WebP and try again. | 图片格式不支持 | 转换格式后重试 |
| 400 | invalid_request_error | 模型给出的英文原因说明（原文） | 参数不被所选模型支持，例如要求特定的 thinking 设置 | 按说明调整参数 |
| 404 | not_found_error | The requested model is not available: <model> | 模型名错误 | 更换模型 |
| 400 | invalid_request_error | The requested model is not available on this endpoint. Please choose another model. | 该接口不提供这个模型 | 更换模型 |
| 502 | api_error | Web search failed. Please try again later, or disable web search. | 联网搜索工具失败 | 稍后重试或关闭联网搜索 |

## 空回说明

「空回」只按整条回复判断：回复结束时从头到尾都没有任何文字、思考或工具调用才算。回复过程中某一段暂时没有内容、长时间思考后才开始输出，都不算空回，会正常返回。

空回时服务端会先自动换线路重试，全部失败后才返回上面第一行的错误，不计费。

## 文案约定

- 对外 `message` 一律英文，不出现中文、内部组件、账号或渠道名称；末尾统一附 `(request-id: ...)`。
- 文案集中在 `src/anthropic/envelope.rs`，不做成配置。
