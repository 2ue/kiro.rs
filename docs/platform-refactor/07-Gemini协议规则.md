# 07 Gemini 协议规则

本章是 `src/platform/gemini/` 的精确规则。

## 0. 协议依据

来源：Google AI Studio API 参考（`aistudio.google.com/api-reference`，2026-11-25）。

| 项 | 内容 |
|---|---|
| 官方服务地址 | `https://generativelanguage.googleapis.com`，路径 `/{version}/{endpoint}`，版本 `v1beta` 与 `v1` |
| 生成 | `POST /{v}/models/{model}:generateContent` |
| 流式生成 | `POST /{v}/models/{model}:streamGenerateContent`，`alt=sse` 时返回 SSE |
| 计数 | `POST /{v}/models/{model}:countTokens` |
| 模型 | `GET /{v}/models`、`GET /{v}/models/{model}` |
| 鉴权 | 请求头 `x-goog-api-key`；查询参数 `key` |
| 请求体 | `contents`（必填）、`systemInstruction`、`tools`、`toolConfig`、`safetySettings`、`generationConfig`（含 `maxOutputTokens`、`thinkingConfig`）、`cachedContent`、`serviceTier`；可带 `model`（`models/{model}`） |
| 响应体 | `candidates`、`promptFeedback`、`usageMetadata`、`modelVersion`、`responseId`、`modelStatus` |
| 结束标志 | `Candidate.finishReason` 非空 |
| usage | `promptTokenCount`（含缓存部分）、`cachedContentTokenCount`、`candidatesTokenCount`、`toolUsePromptTokenCount`、`thoughtsTokenCount`、`totalTokenCount`、四个 `*TokensDetails`、`serviceTier` |
| 错误体 | `{"error":{"code","message","status","details"}}` |
| 缓存 | 隐式缓存，命中计入 `cachedContentTokenCount`；没有缓存写入计费项 |
| 计费 | 输出价包含 thinking token；部分模型按提示长度 ≤200k / >200k 分档 |

## 1. 入口

Gemini 路由的地址是 `/gemini`（默认路由）或 `/gemini/{路由名}`，路由键与地址相同（[08 第 6.3 节](08-平台维度.md#63-路由)）；路由名不能是 `v1`、`v1beta`。Gemini 适配器的 `ingress_routes()` 声明以下路径（相对路由的地址 `P`）：

| 方法 | 路径 | 动作 |
|---|---|---|
| POST | `P/v1beta/models/{model_action}` | 按后缀：`:generateContent` → Generate 非流式；`:streamGenerateContent` → Generate 流式；`:countTokens` → CountTokens |
| POST | `P/v1/models/{model_action}` | 同上 |
| GET | `P/v1beta/models` | ListModels |
| GET | `P/v1beta/models/{model}` | GetModel |
| GET | `P/v1/models`、`P/v1/models/{model}` | 与 Claude 共用的接口路径，按地址所在的平台判定（第 1.2 节） |

一条路由只属于一个平台，由地址前缀决定。Gemini 专属路径（前四行）发到 Claude 路由（`/claude/…`）、停用的路由、没有配的路由名，或者地址没有平台前缀时，返回 404（第 8.2 节格式）。

### 1.1 路径解析

1. `model_action` 是一个路径段，按**最后一个** `:` 拆成 `model` 与 `action`；`action` 不是 `generateContent` / `streamGenerateContent` / `countTokens` → 404 `NOT_FOUND`。
2. `model` 百分号解码，去掉可选前缀 `models/`；结果为空 → 400 `INVALID_ARGUMENT`。
3. `tunedModels/…` 不支持 → 404。
4. `:streamGenerateContent` 下游带 `alt=sse` 时，下游收到 SSE；不带时，下游收到 JSON 数组分帧（`[` 对象 `,` 对象 … `]`，逐个对象写出）。上游一律使用 `alt=sse`；分帧转换不改变每个对象的内容。
5. 用量记录的 `endpoint` 写成模型段替换为 `{model}` 的路径，例如 `/gemini/cc/v1beta/models/{model}:streamGenerateContent`；模型写入 `model` 字段。

### 1.2 `GET P/v1/models` 与 `GET P/v1/models/{model}`

这两条接口路径两个协议都用，归属只看地址所在的平台：

1. 地址在 `/gemini` 下（`/gemini/v1/models`、`/gemini/{路由名}/v1/models`）→ Gemini 处理（ListModels / GetModel），返回 Gemini 格式、Gemini 平台的模型。Key 用第 2 节的三种方式之一带，`Authorization: Bearer` 也可以。路由停用或路由名没配时按 Gemini 格式返回 404。
2. 地址在 `/claude` 下 → Claude 处理（现有行为）。请求带了 `x-goog-api-key` 或查询参数 `key` 也不会改由 Gemini 处理。

不按请求头或查询参数猜协议：同一条路由上这两条路径只有一种应答格式，两个平台有同名模型时返回的也只是路由平台的那一个。

实现：网关入口先把地址换成内部路径（`/claude/…` → Claude 的路由键 + 接口路径，`/gemini/…` 不变）。`gateway::protocol_router::dispatch` 按内部路径定平台：`/gemini` 下的归 Gemini，其余看匹配到的路由（都是 Claude 路由）；结果传给 `DownstreamProtocol::owns_request(method, uri, route_platform)`，Gemini 的实现对共用路径只在平台是 Gemini 时接手。其余接口路径只属于一个协议：`…/v1beta/models…` 与 `POST …/v1/models/{model_action}` 属于 Gemini；`…/v1/messages…` 属于 Claude。协议与地址的平台不符时返回 404，错误体用请求所用协议的格式。

### 1.3 不挂载

`/api/hello`、Interactions、Live、Files、cachedContents、Batch、embedContent、batchEmbedContents 不挂载。

## 2. 下游鉴权

`extract_downstream_key` 按顺序取第一个存在的值：

1. 请求头 `x-goog-api-key`
2. 请求头 `Authorization: Bearer <key>`
3. 查询参数 `key`

校验、准入、额度、`allowedRoutes` 由 `gateway` 处理（不变）。失败 → 401 `UNAUTHENTICATED`；`allowedRoutes` 拒绝 → 403 `PERMISSION_DENIED`。

查询参数 `key` 的值在入站捕获、日志、用量记录、usageDebug / wireDebug 中一律替换为 `***`；转发上游前从 URL 删除。

## 3. 上游 URL

输入：账号 `baseUrl`、下游请求版本 `V`（`v1beta` 或 `v1`）、上游模型 `M`（经账号模型映射）、动作、账号 `authType`。

1. 解析 `baseUrl`，去掉路径末尾全部 `/`。
2. 路径最后一段忽略大小写等于 `v1beta` 或 `v1`：以该段为版本，追加 `/models/{M}:{action}`。
3. 否则追加 `/{V}/models/{M}:{action}`。
4. `M` 作为路径段百分号编码。
5. 查询参数：保留 `baseUrl` 自带参数；加入下游请求的查询参数但删除 `key` 与 `alt`；流式设置 `alt=sse`；`authType = query_key` 时设置 `key=<账号密钥>`。同名参数以后设置者为准。

| baseUrl | 下游请求 | 上游 URL |
|---|---|---|
| `https://generativelanguage.googleapis.com` | `POST /gemini/cc/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse&key=sk-down` | `https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse` |
| `https://relay.example.com/gemini/v1beta` | `POST /gemini/v1/models/gemini-3.8-flash:generateContent` | `https://relay.example.com/gemini/v1beta/models/gemini-3.8-flash:generateContent` |
| `https://relay.example.com/g`（`authType=query_key`） | `POST /gemini/v1beta/models/x:generateContent` | `https://relay.example.com/g/v1beta/models/x:generateContent?key=<账号密钥>` |

账号测试使用 `:generateContent`；模型发现使用 `GET {同规则，无模型段}/models`，版本取 `v1beta`。

## 4. 上游请求头

1. 转发下游全部请求头，经调度层通用过滤（`should_forward_header`：去掉 `host`、`connection`、`content-length`、`transfer-encoding`、`keep-alive`、`proxy-authenticate`、`proxy-authorization`、`te`、`trailer`、`upgrade`、`authorization`、`x-api-key`、`x-goog-api-key`、`cookie`、`accept-encoding`）。
2. 不添加任何版本头。
3. 按账号 `authType` 写入账号密钥：

| `authType` | 写法 |
|---|---|
| `x_goog_api_key` | 请求头 `x-goog-api-key: <key>` |
| `query_key` | 查询参数 `key`（第 3 节），不写请求头 |
| `bearer` | 请求头 `Authorization: Bearer <key>` |

4. 应用账号 `headerOverrides`（黑名单两平台共用）。
5. 缺少 `content-type` 时补 `application/json`。

## 5. 上游请求体

1. 原字节透传。
2. 唯一的改写：请求体存在顶层字符串字段 `model`，且账号模型映射使上游模型 `M` 不等于请求模型时，把该字段改为 `models/{M}`。使用字节级顶层字段替换，不做完整 JSON 往返。
3. 请求体不是 JSON 对象 → 400 `INVALID_ARGUMENT`，不占用账号。其余字段由上游校验。
4. `cachedContent` 与 `fileData.fileUri` 原样透传；它们引用的项目级资源在池内账号上无效时，上游错误按第 8.1 节第 1 行处理。

### 5.1 请求事实

| 字段 | 取值 |
|---|---|
| `requested_model` | URL 中的 `model` |
| `stream` | 动作是否为 `streamGenerateContent` |
| `max_output_tokens` | `generationConfig.maxOutputTokens`，缺失为 `None` |
| `top_level_cache_marker` | `false` |
| `metadata_conversation_id` | `None` |
| `endpoint_label` | 第 1.1 节第 5 条 |

## 6. 流式响应

### 6.1 事件语义（`StreamSemantics`）

上游 SSE 每个事件的 `data` 是一个 `GenerateContentResponse` 对象。

| 判定 | 条件（任一满足即为真） |
|---|---|
| `has_first_output` | 任一 `candidates[i].content.parts[j]` 含非空 `text`（包括 `thought: true` 的思考文本），或含 `functionCall` / `executableCode` / `codeExecutionResult` / `inlineData` / `fileData`；或任一 `candidates[i].finishReason` 非空；或 `promptFeedback.blockReason` 非空 |
| `is_terminal` | 任一 `candidates[i].finishReason` 为非空字符串；或 `promptFeedback.blockReason` 非空 |
| `is_error_event` | `data` 顶层有 `error` 对象 |
| `commits_pre_output` | 与 `has_first_output` 相同 |
| `estimate_output_tokens` | 对全部 `parts[].text` 计 `common::tokens::count_tokens`；每个 `functionCall` 计 1 |
| `stop_reason` | 第一个非空 `candidates[i].finishReason` 或 `promptFeedback.blockReason` |
| `post_output_transform` | `None` |

只含 `thoughtSignature`、`text` 为空的 part 不算首输出。`data: [DONE]` 若出现，SSE模式原样转发且不参与语义判定；JSON数组模式忽略该sentinel及注释，其余非JSON/非对象payload按协议错误收口，追加固定公开错误对象并闭合数组。

### 6.2 首输出前缓冲、换号、保活

使用 `dispatch::stream` 的通用框架：

- 首输出前事件缓冲在内存，首输出出现后一次性下发并进入透传。
- 首输出前出现错误事件、断流、空闲超时、首输出超时 → 按账号 `preOutputStreamRetryMode` 换号。
- 首输出后出现错误事件 → 转发第 8.3 节格式的错误事件并结束，不换号。
- Gemini 下游保活默认关闭，SSE 与 JSON 数组模式都不发送网关定时保活。B15 实测 google-genai Python 1.75.0 将上游注释帧 `: g7 synthetic keepalive` 当作 JSON 解析并抛出 `UnknownApiResponseError`，按第10章的客户端兼容门禁关闭保活。
- Gemini SSE 下游同时过滤上游的注释行及纯注释事件，避免兼容中转发来的保活仍触发客户端解析错误；正常 data、event、id、retry 字段与 data 内容中的冒号不受影响。JSON 数组模式继续忽略注释。此规则只作用于 Gemini；Claude 既有保活策略保持。
- 上游 EOF 时丢弃尚未以空行结束的 SSE 残片；终态判断仅依据完整事件，缺少终态时追加第 8.3 节的固定公开错误。残片不得与错误帧拼接，以免未结束的注释吞掉错误。SSE 下游仅移除流首 UTF-8 BOM。

### 6.3 提前提交

`EarlyCommitProtocol::supported()` 返回 `false`。账号 `preOutputStreamRetryMode` 为 `early_commit`（含继承到全局 `early_commit`）时，Gemini 请求按 `enabled` 执行。`dispatch::failover` 选择提前提交前检查 `adapter.early_commit().supported()`。

### 6.4 usage 改写时机（`UsageCodec`）

- 事件顶层 `usageMetadata` 是 usage 槽。
- 不含终止语义的事件中的 `usageMetadata`：用整形结果改写，**不提交**整形状态（现有中立枚举 `CommitKind::Observe`，语义为preview）。
- 第一个"带终止语义且含 `usageMetadata`"的事件，或终止事件之后第一个含 `usageMetadata` 的事件：改写并**提交**（`CommitKind::Commit`）。
- 提交之后再出现的 `usageMetadata`：写入与提交时相同的 reported 值，不再提交。

### 6.5 模型回写

`returnRequestModel` 生效时，每个含顶层对象的正常事件把 `modelVersion` 改为 URL 中的请求模型；事件没有 `modelVersion` 时补上。错误对象遵循第 8 节固定公开格式，不补模型字段。上游实际模型取本次尝试第一个带 `modelVersion` 的事件，写入用量记录 `upstreamResponseModel`。

## 7. 非流式响应

- 整包读取，上限 16MB（与 Claude 相同）。
- `validate_non_stream_success`：2xx、`content-type` 含 `json`、体为 JSON 对象且顶层含 `candidates` / `promptFeedback` / `usageMetadata` 之一；否则判为协议错误，按现有 `misconfigured_endpoint` 规则换号。
- `usageMetadata` 按路由策略改写并提交；`returnRequestModel` 生效时改写顶层 `modelVersion`，缺失时补上。
- 响应头白名单与 Claude 共用（`content-type`、`content-encoding`、`cache-control`、`retry-after`、`x-should-retry`），写入本系统 `request-id` 与 `x-request-id`；流式加 `x-accel-buffering: no`。

## 8. 错误

### 8.1 上游错误分类（`UpstreamErrorClassifier`）

解析错误体 `error.code`、`error.status`、`error.message`、`error.details[]`（`ErrorInfo.reason`、`RetryInfo.retryDelay`）；无法解析时只用状态码与原文小写文本。按顺序匹配，命中即停：

| # | 条件 | 分类 | 可重试 | 副作用 |
|---|---|---|---|---|
| 1 | 状态 400 / 403 / 404，且 message 含 `cachedcontents/` 或 `files/` | `bad_request` | 否 | 无 |
| 2 | 400 且（`ErrorInfo.reason` = `API_KEY_INVALID` 或 message 含 `api key not valid`） | `auth_error` | 是 | 自动禁用计数 `auth_error` |
| 3 | 403 且 message 含 `leaked`、`denied access`、`suspended` 之一 | `security_lock` | 是 | 自动禁用计数 `security_lock` |
| 4 | 其余 403 | `auth_error` | 是 | 自动禁用计数 `auth_error` |
| 5 | 402；或 `status = RESOURCE_EXHAUSTED` 且 message 含 `prepay`、`credit`、`billing` 之一 | `quota_exhausted` | 是 | 自动禁用计数 `quota_exhausted` |
| 6 | 429；或其余 `RESOURCE_EXHAUSTED` | `rate_limit` | 是 | 冷却时长：`RetryInfo.retryDelay` → `retry-after` 头 → `rateLimitCooldownSecs`；瞬态失败计数 |
| 7 | 400 且 `status = FAILED_PRECONDITION` | `channel_disabled` | 是 | 自动禁用计数 `channel_disabled` |
| 8 | 404 且 message 含 `models/`，并含 `not found` 或 `is not supported` | `model_unavailable` | 是 | 按 `modelUnavailableCooldownMode` |
| 9 | 400 且 message 含 `exceeds the maximum number of tokens` 或 `input token count` | `bad_request`（上下文满子类） | 否 | 无 |
| 10 | 其余 400 | `bad_request` | 否 | 无 |
| 11 | 500、503、504、499、408 | `server_error` | 是 | 瞬态失败计数 |
| 12 | 其余（含裸 404） | `upstream_error` | 裸 404 按 `retryStatusCodes` 判定，其余否 | 无 |

`success_body_is_error`：2xx 响应体顶层有 `error` 对象 → 真。

### 8.2 对外错误（`DownstreamErrorRenderer`）

响应体：

```json
{"error":{"code":<HTTP 状态码>,"message":"<固定公开文案> (error id: <request id>)","status":"<STATUS>"}}
```

| 情况 | HTTP | `status` |
|---|---|---|
| 下游鉴权失败 | 401 | `UNAUTHENTICATED` |
| `allowedRoutes` 拒绝 | 403 | `PERMISSION_DENIED` |
| 准入拒绝、密钥额度耗尽 | 429（带 `retry-after`） | `RESOURCE_EXHAUSTED` |
| 入站请求体超过大小限制 | 413 | `RESOURCE_EXHAUSTED` |
| 本地端点请求媒体类型不支持 | 415 | `INVALID_ARGUMENT` |
| 路由不存在、路由未启用 Gemini、动作不支持 | 404 | `NOT_FOUND` |
| 请求模型不被任何同平台可用账号接受 | 404 | `NOT_FOUND` |
| 最终为上游限流 | 429 | `RESOURCE_EXHAUSTED` |
| 不可重试的 400（含上下文满） | 400 | `INVALID_ARGUMENT` |
| 容量类（无候选、排队超时、平台并发满）与上游过载 | 503 | `UNAVAILABLE` |
| 其余 | 500 | `INTERNAL` |

公开文案使用 `gateway::envelope` 的固定文案常量（与 Claude 同一套）。上游原始错误只写入日志与用量记录。所有对外错误带 `x-error-id`；4xx 带 `x-should-retry: false`。

### 8.3 流中错误事件

```
data: {"error":{"code":503,"message":"<固定公开文案> (error id: <id>)","status":"UNAVAILABLE"}}

```

发出后结束流。下游 JSON 数组模式下，把同一对象作为数组最后一个元素写出，再写 `]`。

## 9. 模型名

- 请求侧：账号模型映射的输入是 URL 中的 `model`，输出 `M` 写入上游 URL（第 3 节）与请求体顶层 `model`（第 5 节第 2 条）。
- 响应侧：第 6.5 节、第 7 节。

## 10. usage

读写公式与整形差异见 [08 第 3 节](08-平台维度.md#3-usage-整形)。

## 11. 本地端点（`LocalEndpointRenderer`）

### 11.1 countTokens

`POST P/{v}/models/{model}:countTokens`：本地估算，不调用上游、不占账号、不消耗额度。

- 请求体为 `{"contents":[...]}` 或 `{"generateContentRequest":{...}}`，按其中 `contents`、`systemInstruction`、`tools` 估算（估算规则见 [08 第 3.4 节](08-平台维度.md#34-输入-token-估算)）。
- 响应：`{"totalTokens": N}`，`N` 最小为 1。

### 11.2 models

- `GET P/v1beta/models` 列出目录中 `platform = gemini`、`listed = true`、通过路由的 Gemini 模型规则（[08 第 6.3 节](08-平台维度.md#63-路由)）、且至少一个该路由可用的 Gemini 账号接受的模型。
- 条目：

```json
{
  "name": "models/<id>",
  "baseModelId": "<id>",
  "version": "",
  "displayName": "<目录 display_name>",
  "description": "",
  "inputTokenLimit": <目录 max_input_tokens>,
  "outputTokenLimit": <目录 max_output_tokens>,
  "supportedGenerationMethods": ["generateContent", "streamGenerateContent", "countTokens"]
}
```

- 列表响应 `{"models":[...]}`，一次返回全部；接受 `pageSize`、`pageToken` 参数但忽略，不返回 `nextPageToken`。
- `GET P/v1beta/models/{model}` 返回单个条目；不在列表中 → 404 `NOT_FOUND`。

## 12. 账号探测（`AccountProbe`）

- 测试请求：`POST …/models/{model}:generateContent`，请求体 `{"contents":[{"role":"user","parts":[{"text":"ping"}]}],"generationConfig":{"maxOutputTokens":8}}`；`model` 取账号 `supportedModels` 第一项，为空时取 Gemini 内置目录第一项。
- 模型发现：`GET …/models`，解析 `models[].name`，去掉 `models/` 前缀；只保留 `supportedGenerationMethods` 含 `generateContent` 的条目。

## 13. 测试样本

G3 阶段用真实 Gemini 上游录制样本，存入 `tests/fixtures/gemini/`：

| 目录 | 内容 |
|---|---|
| `stream/` | 纯文本、函数调用、思考、多候选、安全拦截（`blockReason`）、`MAX_TOKENS` 结束 |
| `non_stream/` | 同上 |
| `errors/` | 400 参数错误、400 key 无效、403、404 模型不存在、429、503；各保存响应头与响应体 |

本章第 6–8 节的判定与分类以这些样本为测试输入。
