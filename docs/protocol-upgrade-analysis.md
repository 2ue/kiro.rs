# 协议升级分析：kiro-cli 真实抓包对照 kiro.rs 协议层

状态：分析稿（2026-12-30）。只分析不改码。
数据源与参照：

- 抓包：`D:\kiro\kiro-cli-capture\`（kiro-cli 3.14.0，Windows x64，OAuth GitHub 登录，2026-12-25/26，911 对请求/响应；`raw\` 每流一个 JSON，`parsed\index.json` 含解析摘要；`reports\protocol-analysis.md` 为既有分析，本文不重复其内容，只引用其结论）
- 源码：`D:\kiro\kiro.rs`（main，本次分析基于工作区现状；行号以当前文件为准）
- 开源参照：caigee-cmd/cli2api（v0.8.18，`internal/providers/kiro/`）、quorinex/kiro-go（`proxy/kiro.go`）、hueyexe/open-kiro（`proxy`）、sunerpy/kiro-provider（docs/audits）、cheaper-inference/OmniRoute PR #20529（**已关闭未合并**）、nopperabbo/kiroxy、decolua/9router PR #5716
- 既有内部文档：`docs/endpoint-protocol-selection-redesign.md`（端点矩阵与交互问题，本文不重复）、`docs/kiro-related-projects-fingerprint-upstream-comparison-20260920.md`（项目横评）

判断标记：【兼容】影响上游能否正常工作；【拟真】影响流量指纹与真实 CLI 的一致程度；【正确】协议语义正确性。证据不足的条目明确标注「证据不足，不建议动」。

---

## 一、抓包事实总览（先看这个）

### 1.1 端点 × 操作矩阵（按 parsed/index.json 全量统计）

| 上游 | 方法/路径 | x-amz-target / 形态 | 次数 | 用途 |
|---|---|---|---:|---|
| `runtime.us-east-1.kiro.dev` | `POST /` | `KiroRuntimeService.GetFeatureConfiguration` | 56 | 会话级特性旗标握手，body `{"origin":"KIRO_CLI","version":"3.14.0","profileArn":…}` |
| `runtime.us-east-1.kiro.dev` | `POST /` | `KiroRuntimeService.InvokeMCP` | 65 | MCP JSON-RPC（tools/list 为主），body 为 JSON-RPC 2.0 |
| `runtime.us-east-1.kiro.dev` | `POST /` | `AmazonCodeWhispererStreamingService.InvokeMCP` | 2 | MCP tools/call（web_search 实测走这条，idx 236/774） |
| `runtime.us-east-1.kiro.dev` | `POST /` | `KiroRuntimeService.GenerateAssistantResponse` | 13 | v2 对话（新 wire，aws-sdk-js UA） |
| `runtime.us-east-1.kiro.dev` | `POST /` | `AmazonCodeWhispererStreamingService.GenerateAssistantResponse` | 8 | v2 对话（旧 wire，aws-sdk-rust UA；仅 `websearch_v2` 用例） |
| `runtime.us-east-1.kiro.dev` | `POST /v1/responses` | （无 target，JSON body + SSE） | 103 | v3 对话（OpenAI Responses 风格） |
| `management.us-east-1.kiro.dev` | `POST /` | `KiroControlPlaneBearerService.ListAvailableModels` | 57 | 模型目录 |
| `management.us-east-1.kiro.dev` | `POST /` | `KiroControlPlaneBearerService.GetUserPreference` | 58 | 偏好（body 含 `filter:["MODEL_FALLBACKS"]`） |
| `management.us-east-1.kiro.dev` | `POST /` | `KiroControlPlaneBearerService.GetUsageLimits` | 54 | 用量 |
| `telemetry.us-east-1.kiro.dev` | `POST /v1/metrics`、`/v1/traces` | OTLP（UA `OTel-OTLP-Exporter-JavaScript/0.217.0`，头 `x-kiro-machineid`/`x-kiro-profile-arn`） | 116 | 遥测（本文不展开） |
| `client-telemetry.us-east-1.amazonaws.com` | `POST /metrics` | aws-sdk-rust `api/toolkittelemetry/1.0.0` | 146 | AWS 侧遥测（不展开） |
| `app.kiro.dev/service/KiroWebBearerService/...` | `POST` | CBOR（`smithy-protocol: rpc-v2-cbor`，UA `aws-sdk-js/1.0.0`，头 `X-Kiro-Idp: Github`） | 106 | 配置清单/用户设置 |

关键结论：**kiro-cli 3.14.0 的「runtime 根路径」不再只有一种 wire**。同一个 `POST /` 上并存四种 x-amz-target，其中对话主路径是 `KiroRuntimeService.GenerateAssistantResponse`（13 次，JS SDK 身份），旧 `AmazonCodeWhispererStreamingService` wire（8 次，rust SDK 身份）只出现在 `websearch_v2` 用例。两者在同一抓包内均返回 200（legacy 响应为 `application/vnd.amazon.eventstream`；KRS 响应同为 event-stream，见 20261225-1433xx 段落配对样本）。

### 1.2 GetFeatureConfiguration 与 create_response_api 旗标（本次最有价值的交叉验证）

- 抓包 idx 38（`raw\20261225-143208-00079-req.json` → `00080-resp.json`）：`POST /` + `x-amz-target: KiroRuntimeService.GetFeatureConfiguration`，body `{"origin":"KIRO_CLI","version":"3.14.0","profileArn":"arn:…EHGA3GRVQMUK"}`；响应 `{"configuration":{<sha256 哈希键>: true|false|"create_response", …}}`，其中两个键的值是字符串 `"create_response"`。
- cli2api `constants.go`（v0.8.18）：`featureConfigSalt = "kiro-feature-config-key-salt-3e9b1d7a"`，`createResponseFlag = "create_response"`；`route.go`：旗标键 = `sha256(salt + "create_response_api")`。
- 本地验证：`sha256("kiro-feature-config-key-salt-3e9b1d7a" + "create_response_api")` = `8242f5d7e306898a…`，**与抓包响应中值为 `"create_response"` 的键完全一致**。抓包账号（OAuth GitHub）处于 CreateResponse 生效状态——这与该账号 103 次 `/v1/responses` 流量吻合。
- 含义：账号是否必须走 `/v1/responses` 由上游特性旗标决定；被迁移账号走旧 wire 会得到 429 `USER_REQUEST_RATE_EXCEEDED`（cli2api `route.go` 注释、tanu360/kiro-reverse-api README、9router PR #5716 同源结论）。我们的 `kiro.rs` 网关目前没有任何 featureConfiguration 逻辑（全库 grep 无 `featureConfiguration|GetFeature|create_response`），只在 `provider.rs:2973` 把 `USER_REQUEST_RATE_EXCEEDED` 当作 429 reason 处理。

### 1.3 三种对话 wire 的头集合（first-seen 顺序，来自 raw 头数组）

v3 `/v1/responses`（103 次，3 种变体）：

```
content-type | x-amzn-kiro-origin | x-amzn-codewhisperer-optout | x-amzn-kiro-profile |
authorization | user-agent | x-amzn-kiro-fallback(99/103) | x-amzn-kiro-attempt(63/103) |
content-length | host | connection
```

- `content-type: application/json`；`x-amzn-kiro-origin: KIRO_CLI`；`x-amzn-kiro-profile: <arn>`；`x-amzn-kiro-fallback: 0;max=0`；`x-amzn-kiro-attempt: 1;max=3`（主聊天）——**session-title/general-task-execution 这类后台任务请求不带 attempt（40/103 只带 fallback）**；另有 4 次 `attempt=1;max=4`（重试上限被抬高的变体，idx 240 等）。
- `user-agent: KiroCLI/3.14.0 KAS/0.66.182 os/windows md/appVersion-3.14.0 app/AmazonQ-For-CLI acp-client/kiro-cli-non-interactive`（抓包全部来自 `--no-interactive`；交互式后缀未在抓包出现，无法核对）。
- 无 `accept`、无 `accept-encoding`、无 `x-amz-date`。

v2 新 wire `KiroRuntimeService.GenerateAssistantResponse`（13 次）：

```
content-type(x-amz-json-1.0) | x-amz-target | content-length | x-amzn-kiro-client-attribution |
x-amzn-kiro-mode-identifier | x-amzn-kiro-fallback | x-amz-user-agent | user-agent | host |
amz-sdk-invocation-id | amz-sdk-request | x-amzn-kiro-attempt | authorization | connection
```

- `x-amzn-kiro-client-attribution: kiro-cli`；`x-amzn-kiro-mode-identifier: default-v2`。
- `x-amz-user-agent: aws-sdk-js/1.0.0 KiroCLI/3.14.0 KAS/0.66.182 os/windows md/appVersion-3.14.0 app/AmazonQ-For-CLI acp-client/kiro-cli-non-interactive`
- `user-agent: aws-sdk-js/1.0.0 ua/2.1 os/win32#10.0.19044 lang/js md/nodejs#22.23.4 api/kiroruntime#1.0.0 m/N KiroCLI/3.14.0 KAS/0.66.182 os/windows md/appVersion-3.14.0 app/AmazonQ-For-CLI acp-client/kiro-cli-non-interactive`（idx 143 全文）

v2 旧 wire `AmazonCodeWhispererStreamingService.GenerateAssistantResponse`（8 次，idx 4 等）：

```
content-type | x-amz-target | content-length | user-agent | x-amz-user-agent |
x-amzn-codewhisperer-optout | x-amzn-kiro-attempt | x-amzn-kiro-fallback | authorization |
amz-sdk-request | amz-sdk-invocation-id | accept | accept-encoding | host
```

- `user-agent: aws-sdk-rust/1.6.0 ua/2.1 api/codewhispererstreaming/0.1.19636 os/windows lang/rust/1.94.1 md/appVersion-3.14.0 app/AmazonQ-For-CLI`；`x-amz-user-agent: … m/F app/AmazonQ-For-CLI`；`accept: */*`；`accept-encoding: gzip`；带 optout=false、attempt、fallback。

management `ListAvailableModels`（57 次，idx 2 为代表）：

```
content-type(x-amz-json-1.0) | x-amz-target(KiroControlPlaneBearerService.ListAvailableModels) |
content-length | user-agent(aws-sdk-rust/1.6.0 ua/2.1 api/kirocontrolplanebearer/0.1.0 os/windows
lang/rust/1.94.1 md/appVersion-3.14.0 app/AmazonQ-For-CLI) | x-amz-user-agent(… m/F,C …) |
x-amzn-codewhisperer-optout(false) | authorization | amz-sdk-request(attempt=1; max=3) |
amz-sdk-invocation-id | accept(*/*) | accept-encoding(gzip) | host
```

- body：`{"origin":"KIRO_CLI","profileArn":"arn:…"}`。**没有 `x-amzn-kiro-profile-arn` 头**（profileArn 只在 body）。

### 1.4 v3 请求体结构（103 次全部核对）

顶层键序（JSON 原文顺序，非字典序）：

```
model, input, tools?, stream, origin, profileArn, metadata, reasoning?
```

- `tools` 仅在客户端带工具时出现（63/103 带 tools；session-title 类不带）；`reasoning` 仅在用户显式 effort 时出现（58/103）。
- `metadata` 恒为 5 键、固定顺序：`kiro:agent_mode`、`kiro:mode_identifier`、`kiro:conversation_id`、`kiro:root_conversation_id`、`kiro:agent_continuation_id`。
  - `kiro:agent_mode` 取值：`default-v2`×61（主聊天）、`session-title`×40（simple-task 后台标题）、`general-task-execution`×2；`kiro:mode_identifier` 恒 `default-v2`。
  - 主聊天：`conversation_id == root_conversation_id == sess_<uuid>`，continuation 每轮重新生成（与既有报告 §3.5 一致）；session-title/general-task：`conversation_id` 为裸 uuid（新会话），`root_conversation_id` 仍指向父 `sess_…`。
- `input` 元素形态：`{"role":"user","content":<str|parts>}`、`{"role":"assistant","content":…}`、`{"type":"function_call","call_id","name","arguments"}`、`{"type":"function_call_output","call_id","output"}`、`{"type":"reasoning",…}`；图片为 `content:[{"type":"input_image","image_url":"data:image/png;base64,…"}]`（2 处）。
- `reasoning`：主聊天 `{"effort":"low|medium|high|xhigh|max"}`；`claude-opus-5`/`claude-haiku-5.5` 为 `{"type":"adaptive","effort":"…"}`（各 1 次）。
- 响应 SSE：`event:` + `data:`，事件带 `sequence_number`；事件类型 16 种（详见既有报告 §3.2），`response.created`/`in_progress`/`*_part.*` 为空载荷信令，真正承载数据的是 `*.delta`、`*_done`、`response.completed`（usage/credits）。

### 1.5 v2 请求体结构（两种 wire 分别核对）

新 wire（idx 143 全文，`KiroRuntimeService`）：

```
顶层: conversationState, profileArn, agentMode("default-v2"), additionalModelRequestFields
      additionalModelRequestFields = {"output_config":{"effort":"medium"}}
conversationState 键序: currentMessage, chatTriggerType, conversationId, history,
      agentContinuationId, agentTaskType, rootConversationId
userInputMessage 键序: content, userInputMessageContext, origin("KIRO_CLI"), modelId
userInputMessageContext: {tools:[…], envState: null}   ← envState 显式 null
chatTriggerType "MANUAL", agentTaskType "vibe"
history: 交替 user/assistant，userInputMessage 带 origin+modelId
工具集(v3引擎同名): execute_pwsh, read_file, fs_write, str_replace, web_fetch,
      invoke_sub_agent, load_resource, tool_call（8 个）
响应: application/vnd.amazon.eventstream 二进制（:event-type initial-response/
      assistantResponseEvent/toolUseEvent/metadataEvent…，与既有报告 §4 一致）
```

旧 wire（idx 4，`AmazonCodeWhispererStreamingService`）：

```
顶层: conversationState, profileArn（无 agentMode、无 additionalModelRequestFields）
conversationState 键序: conversationId, history, currentMessage, chatTriggerType, agentTaskType
userInputMessageContext: {envState:{operatingSystem,currentWorkingDirectory}, tools:[…]}
工具集(v2引擎13个): code, glob, goal, grep, introspect, read, shell, subagent,
      todo_list, use_aws, web_fetch, web_search, write
```

MCP（idx 40/236）：JSON-RPC 2.0 body（`id/method/profileArn/jsonrpc/params`），`tools/list` 走 `KiroRuntimeService.InvokeMCP`（响应 `application/x-amz-json-1.0` 直返 JSON），`tools/call` 走 `AmazonCodeWhispererStreamingService.InvokeMCP` 且 **`x-amzn-kiro-profile-arn` 排在所有头最前面**（idx 236），响应为 event-stream。

---

## 二、逐项差异清单（抓包事实 → 当前实现 → 差异 → 判断）

### A. `/v1/responses`（`cli-responses` 身份）——整体高度一致，仅存低价值差异

**A1. 头集合与值：一致（无差异）**
抓包：§1.3 v3 头集合。当前实现：`src/kiro/endpoint/responses.rs:224-242`（`decorate_api`）逐头对照——`x-amzn-kiro-origin`（`:226`）、`x-amzn-codewhisperer-optout=false`（`:227`）、`x-amzn-kiro-fallback: 0;max=0`（`:228`）、`x-amzn-kiro-attempt: 1;max=3`（`:229`）、`host`（`:231-234`）、`x-amzn-kiro-profile`（`:236-240`）、UA 常量 `CLI_CLIENT_VERSION=3.14.0`/`KAS_CLI_VERSION=0.66.182`（`:37-39`，UA 拼装 `:109-123`）与抓包逐字符一致。`content_type()`（`:175-177`）= `application/json`。provider 层补充 `Connection: close`（`provider.rs:14846`），抓包 `connection: close` 吻合（mitm 场景下该头来自客户端栈，方向一致）。
判断：**不改**。这是全仓库拟真度最高的一段，动它只有风险没有收益。

**A2. `x-amzn-kiro-attempt` 的条件性与 `max=4` 变体：真实 CLI 会省略/抬高，我们恒发**
抓包：attempt 仅在主聊天出现（63/103），session-title/general-task 不带；4 次 `1;max=4`（§1.3）。
当前实现：`responses.rs:229` 恒发 `1;max=3`。
差异：对主聊天流量无差异；对「网关自己模拟后台小任务」这种我们本就不产出的流量才有差异。
判断：**不改**【拟真收益≈0】。我们网关的请求全部是用户对话轮；只有在将来实现网关侧会话标题/子任务时才需要按任务类型省略 attempt。

**A3. `metadata.kiro:agent_mode` 固定 `default-v2`，真实 CLI 按任务类型取 3 种值**
抓包：§1.4（`default-v2`×61、`session-title`×40、`general-task-execution`×2，且 session-title 的 `conversation_id` 为裸 uuid、root 指向父会话）。
当前实现：`src/kiro/model/requests/responses.rs:13`（`DEFAULT_AGENT_MODE`）、`:103-112`（metadata 5 键，agent_mode=mode_identifier=default-v2，conversation_id=root=conversationState.conversationId）。
差异：主聊天路径完全一致；后台任务路径我们不存在。
对照社区：cli2api `payload.go:275-277` 只发 3 个 metadata 键（无 root_conversation_id/mode_identifier）；kiro-go 同类更简。**我们的 5 键结构与抓包一致，拟真度高于社区实现**。
判断：**不改**。网关不产生 session-title 流量；若未来加内建标题生成，再按抓包补 `session-title` 形态（含裸 uuid conversation_id）。

**A4. JSON 顶层键序：真实 CLI 非字典序，我们序列化为字典序**
抓包：§1.4 键序 `model,input,tools?,stream,origin,profileArn,metadata,reasoning?`。
当前实现：`model/requests/responses.rs:87-116` 按插入序 `insert`，但 `Cargo.toml:24` 的 serde_json 未启用 `preserve_order`（`Cargo.lock` serde_json 1.0.148 无 `indexmap` 依赖），实际输出为字典序 `input,metadata,model,origin,profileArn,reasoning,stream,tools`。
差异：键序不同。语义无影响（JSON 对象无序）。
判断：**证据不足，不建议动**。无任何上游按键序校验的证据（抓包内两种客户端、多种 SDK 的键序本就不同）；启用 `preserve_order` 会引入 indexmap、改变全库 `Value` 分配行为，而 `cli.rs` 的字节一致性/perf 预算测试（`cli.rs:599-623`、`:704`）是围绕当前行为建立的。除非未来出现键序敏感的风控证据，不值得付这个成本。

**A5. `reasoning` 字段映射语义：一致（含 adaptive 形态）**
抓包：effort 由模型 schema 决定，`claude-opus-5`/`claude-haiku-5.5` 为 `{"type":"adaptive",…}`（§1.4）。
当前实现：`model/requests/responses.rs:371-394`——优先 `additionalModelRequestFields.reasoning.effort`，否则 `output_config.effort` + `thinking.type=="adaptive"` 决定是否带 `type` 字段；`thinking` 为 disabled 时整体剥除（`mod.rs` 的 `normalize_output_config_thinking_compatibility_json`，`cli.rs:243/258` 复用）。
判断：**不改**。转发语义等价：客户端给什么形就发什么形，与抓包观察到的「不同模型不同形态」自洽（形态由客户端 schema 决定，不是端点职责）。

**A6. SSE 响应事件覆盖：完备**
抓包：16 种事件、`sequence_number` 字段（§1.4；SSE 样本 `raw\20261225-143215-00092-resp.json`，响应头 `Content-Type: text/event-stream`、`Transfer-Encoding: chunked`、`x-amzn-RequestId`）。
当前实现：`src/kiro/parser/sse.rs` 消费 `output_text.delta`（`:134`）、`reasoning_text.delta`（`:148`）、`output_item.added/done`（`:162/:221`）、`function_call_arguments.delta/done`（`:188/:209`）、`response.completed`（`:274,297`，含 usage/credits/context）、`error|response.failed`（`:275`）；`created/in_progress/*_part.*` 等空载荷事件忽略。工具调用的「done 事件补发缺失参数」兜底（`:243-261`）与抓包中「参数全部经 delta 送达」的行为兼容。
判断：**不改**。抓包事件集合全部可被消费或安全忽略。

### B. 旧 v2 wire（`cli` 端点）——语义可用，身份串与头存在漂移

**B1. UA/SDK 版本串漂移（最便宜的一处拟真缺口）**
抓包：`aws-sdk-rust/1.6.0 ua/2.1 api/codewhispererstreaming/0.1.19636 os/windows lang/rust/1.94.1 md/appVersion-3.14.0 app/AmazonQ-For-CLI`（idx 4；management 为 `api/kirocontrolplanebearer/0.1.0`，idx 2）。
当前实现：`cli.rs:58-64` `aws-sdk-rust/1.3.15 … api/codewhispererstreaming/0.1.16551 … lang/rust/1.92.0`；`:73-79` management 用 `api/codewhispererruntime/0.1.16551`。
差异：SDK 版本（1.3.15 vs 1.6.0）、模型 api 版本（0.1.16551 vs 0.1.19636 / 0.1.0）、rust 语言版本（1.92.0 vs 1.94.1）。
对照社区：kiro-go/open-kiro 的 CLI 身份同为旧 rust 串（未跟进 3.14 的实际指纹），kiroxy 实测 aws-sdk-rust UA 对 Builder ID 账号会被网关拒（其 `internal/kiroclient/client.go` 注释），说明这些字符串被上游生态当成真实信号使用。
判断：**值得改（拟真，低成本、零语义风险）**。把常量对齐 2026-12 抓包值；`md/appVersion-{effective_kiro_version}` 机制保留（配置为 3.14.0 时与抓包逐字符一致）。注意 external-IdP/OAuth 场景我们走 ide 族身份，不受影响。

**B2. v2 对话主路径 x-amz-target：真实 CLI 已切到 `KiroRuntimeService`，我们仍用 `AmazonCodeWhispererStreamingService`**
抓包：同账号同 CLI 内两种 target 并存且都成功（§1.1/§1.5）；新 wire 带 `agentMode`/`additionalModelRequestFields` 顶层字段、CS 内 `agentContinuationId`/`rootConversationId`、`x-amzn-kiro-client-attribution`/`mode-identifier` 头、aws-sdk-js UA。
当前实现：`cli.rs:155-176`（target `:158-160`）= 旧 wire；无 client-attribution/mode-identifier（全库 grep 无）。
对照社区：kiro-go `proxy/kiro.go`、open-kiro `proxy`、cli2api `legacy.go`、kiroxy 全部固定旧 target——**社区共识就是旧 wire**；OmniRoute PR #20529 试过 v3 化但**已关闭未合并**。cli2api `doc.go` 明确「CreateResponse 是新账号主路径，generateAssistantResponse 是旗标未开启时的 fallback」，即旧 wire 仍是官方兼容面。
判断：**保持旧 target 为默认，不建议在本轮迁移 KiroRuntimeService**【兼容 > 拟真】。依据：(a) 旧 wire 在抓包内仍被上游正常服务；(b) 迁移需要成套换 UA/头/体结构/事件解析（event-stream 解码已有，但新 wire 的字段面不同），改动面大；(c) 没有任何证据表明旧 wire 将被强制下线。若后续出现「旧 wire 收到版本淘汰错误」（OmniRoute PR 描述过的 `This version of Kiro is no longer supported`），那时按 §五 P1 的旗标探测自然路由到 `/v1/responses`，而不是硬迁移。

**B3. 旧 v2 缺 `x-amzn-kiro-attempt`/`x-amzn-kiro-fallback` 头**
抓包：旧 wire 带 attempt=1;max=3 + fallback=0;max=0（§1.3 第三组）。
当前实现：`cli.rs:155-176` 未发这两个头（它们目前只出现在 responses.rs）。
判断：**可改（拟真，3 行）**，与 B1 同批做。无兼容风险（真实 CLI 同路径就在发）。

**B4. MCP 路由：真实 CLI 走 `runtime /` 的 `InvokeMCP`，我们走 `q.{region}.amazonaws.com/mcp`**
抓包：§1.5（tools/list 走 `KiroRuntimeService.InvokeMCP` + x-amz-json-1.0；tools/call 走 `AmazonCodeWhispererStreamingService.InvokeMCP` 且 profile-arn 头置首）。
当前实现：`cli.rs:117-120`（mcp_url = `q.…/mcp`）+ `compat.rs:110-112`；`decorate_mcp`（`cli.rs:178-197`）用 `content-type: application/json`、UA 为 CLI rust 串、`x-amzn-kiro-profile-arn` 按占位符规则。
差异：host、路径、content-type、x-amz-target 全不同；我们多发了 CLI UA 串（抓包 MCP 用 JS UA）。
判断：**暂不改，列为 P3 观察项**【兼容优先】。理由：现有 `/mcp` 直连路径是已被现网验证的可用通道（无上游拒绝证据）；换成 InvokeMCP 需要同时迁移 target、content-type、profile 头位置与响应形态（直返 JSON vs event-stream 两态），回归面大。若未来 MCP 通道出现上游收紧迹象（404/403），再按抓包 idx 40/236 的形态对齐。

**B5. 模型目录 target：真实 CLI 用 `KiroControlPlaneBearerService.ListAvailableModels`，`cli` 端点仍用 `AmazonCodeWhispererService`**
抓包：§1.3 management 组——CB service target、无 profile-arn 头、profileArn 在 body、UA `api/kirocontrolplanebearer/0.1.0 m/F,C`。
当前实现：`cli.rs:199-225`（target `:203-206`、UA `:73-79`、profile-arn 头 `:215-217`、body `:139-153` 与抓包一致）。
对照：`responses.rs:248-267` 已经用 CB service target + body 内 profileArn，与抓包一致——`cli-responses`/`ide-responses` 身份在这条上是对的，**只有 `cli` 旧端点落后**。
差异：target 名、UA api 名、多余的 `x-amzn-kiro-profile-arn` 头。
判断：**值得改（P2）**【拟真 + 未来兼容】。依据：真实 CLI 3.14 的模型目录只走 CB service；CB 响应含 `rateMultiplier`/`supportedInputTypes`/`tokenLimits`/`additionalModelRequestFieldsSchema`（抓包响应样本，`responses.rs:183-190` 的注释已记录该动机）。风险控制：仅在确认部署未依赖旧 target 的本地 mock（`kiroUpstreamBaseUrl`）时切换，或给旧 target 保留一个配置回退。注：旧 target 在抓包中一次都没出现，无法证明 management 仍接受它——这正是「改」的依据，也是需要灰度的原因。

**B6. `GetFeatureConfiguration` 握手与 create_response_api 旗标：我们完全缺失**
抓包：§1.2（56 次握手；盐值/键值交叉验证成立）。
当前实现：无（全库无 featureConfiguration；`provider.rs:2973` 仅识别 429 reason）。
对照社区：cli2api `route.go` 完整实现（15 分钟缓存 + 429 触发 recheck；API key 恒走 legacy）；KevinWang15/kiro 同模式；9router PR #5716 在 legacy 429 `USER_REQUEST_RATE_EXCEEDED` 时回退到 `/v1/responses`。
判断：**本轮最高价值缺口（P1）**【兼容/可用性】。依据：(a) 上游正在把账号分批迁到 CreateResponse-only，被迁账号在旧 wire 上表现为带 `USER_REQUEST_RATE_EXCEEDED` 的 429，重试/换号都救不了；(b) 我们的候选链（`endpoint/mod.rs:163-202`）目前按「端点支持认证类型」切换，不感知旗标，`cli`→`cli-responses` 的降级需要人工改配置；(c) 抓包证明官方 CLI 每会话先握手再选路。最小实现：对 `cli` 端点凭据在会话建立时发一次 GetFeatureConfiguration（POST runtime /，§1.2 形态），缓存旗标；命中 create_response 时把推理操作路由到 `cli-responses`（其 `supports_auth_kind` 已含 ApiKey）；legacy 收到 `USER_REQUEST_RATE_EXCEEDED` 429 时触发旗标 recheck 并降级。API-key 凭据可直接沿用 cli2api 结论（API key 恒 legacy）作为初版，再按实测放开。

### C. 横切项

**C1. `Connection: close` / `accept-encoding: gzip`**
抓包：v3/KRS 主变体无 accept-encoding；旧 wire 有 `accept-encoding: gzip` + `accept: */*`（rust SDK 行为）。
当前实现：不设 accept-encoding；显式 `Connection: close`（`provider.rs:14846/13755`）。
判断：**不改**。抓包中 `connection` 头受 mitm 客户端栈影响，不构成指纹结论；accept-encoding 缺席反而与主流变体一致。

**C2. `x-amzn-kiro-profile-arn` 头位置（InvokeMCP tools/call 排首位）**
抓包：idx 236 该头在 content-type 之前。
当前实现：各端点把它插在装饰序列末尾。
判断：**证据不足，不建议动**。头顺序对 HTTP 语义无影响，也无上游校验证据；真实 CLI 内部这只是 JS/rust 两个 SDK 栈的装配差异。

**C3. 遥测面（telemetry/client-telemetry/app.kiro.dev CBOR）**
抓包：§1.1 后三行。当前实现：网关不产生这些流量（它们是 CLI 客户端自身的遥测/配置面）。
判断：**不改**。网关扮演的是「推理通道」而非完整 CLI；模拟遥测会引入与真实账号行为冲突的写入，反而增加风控暴露。`x-kiro-machineid`（抓包 per-machine uuid）已由我们的 machine_id 体系覆盖账号级隔离（见既有横评文档结论）。

---

## 三、社区共识 vs 我们独有的偏差

社区共识（多个独立实现一致的 wire 细节，我们没有偏离）：

| wire 细节 | 佐证 | 我们 |
|---|---|---|
| CLI 对话 = `POST runtime/{region}.kiro.dev/` + `AmazonCodeWhispererStreamingService.GenerateAssistantResponse` + `x-amz-json-1.0` + origin `KIRO_CLI` | kiro-go、open-kiro、cli2api legacy.go、kiroxy target.go | 一致（`cli.rs`） |
| API key 走 CLI runtime、`tokentype: API_KEY`、不发 profileArn/IDE 语义 | kiro-go（`IsAPIKeyAccount` 清空 profileArn）、kiroxy | 一致（`cli.rs:169-171`、responses.rs `Auto` 语义） |
| optout：CLI 路径 `false`，IDE 路径 `true` | kiro-go `proxy/kiro.go`（注释明确「CLI captures use optout=false」） | 一致（cli.rs `false` / compat.rs `true`） |
| `/v1/responses` 头：`x-amzn-kiro-origin`、optout、`x-amzn-kiro-attempt`、`x-amzn-kiro-profile`、KiroCLI/KiroIDE UA | cli2api `route.go applyResponsesHeaders`、9router #5716、gist 5f019d6 | 一致（responses.rs；CLI 身份的 optout=false 与抓包一致，cli2api 的 optout=true 是 IDE 身份） |
| reasoning effort 透传 `{"effort":…}` / adaptive | cli2api payload.go、OmniRoute #21719 | 一致 |
| 模型目录走控制面 CB service（/v1/responses 身份下） | cli2api、kiro-provider（`rateMultiplier` 等字段） | 一致（responses.rs:248-267） |

社区有而我们缺的（= 真实抓包证实、值得补的）：

1. **feature flag 探测与 CreateResponse 路由**（§B6，P1）。
2. **`KiroRuntimeService.*` 操作族**（对话/握手/MCP，§1.1；仅作观察项，暂不迁移）。
3. **MCP 经 runtime `/` 的 InvokeMCP**（§B4，观察项）。

我们独有且优于社区的（不要在重构中丢掉）：

1. v3 metadata 完整 5 键 + root_conversation_id 语义（社区普遍 3 键）。
2. UA 与抓包逐字符一致（含 KAS 版本、acp-client 后缀、os 值可配）。
3. `x-amzn-kiro-profile` / profile-arn 的占位符与凭据类型规则（`protocol.rs` 的 resolve 族；kiroxy 的踩坑记录证明这些规则是真实约束：Builder ID 无 profile 必须 AmazonQ target，social 带 profile 用 CodeWhisperer）。
4. 字节级 no-op 变换保证（`cli.rs:599-701`）与转义键反绕过（`orig\u0069n`，`mod.rs:229-258`）——社区实现普遍整包重序列化，会丢数字精度/键序/空白。

我们独有但方向存疑的（本次分析发现的落后点）：§B1 版本串漂移、§B5 模型目录旧 target、§B6 旗标缺失。

---

## 四、证据不足、明确不建议动的清单

| 项 | 为什么证据不足 |
|---|---|
| HTTP 头顺序对齐（A1/B2/C2） | 抓包内同一 CLI 因 SDK 栈不同产生多种头序，上游两种都接受；无校验证据 |
| JSON 键序 preserve_order（A4） | 上游为 JSON 解析器；无键序敏感证据；改动有全局分配/回归成本 |
| 交互式 CLI 的 UA 后缀 | 抓包全部来自 `--no-interactive`，交互形态未采样 |
| `x-amzn-kiro-fallback` 缺失的 4 次（attempt 有 fallback 无） | 样本过少、无法归因（可能是客户端内部重试状态机），恒发 fallback 与 99/103 主流一致 |
| KiroRuntimeService 强制迁移时间表 | 同一账号两种 wire 并存均成功；无淘汰公告 |
| `Accept: text/event-stream`（cli2api 在 /v1/responses 上发） | 抓包 CLI 不发 accept；以抓包为准 |
| 遥测面模拟（C3） | 无上游校验需求证据；有反作用风险 |
| 第二个值为 `"create_response"` 的旗标键（d569f717…） | 无法从盐值反推名称，样本只有一份抓包 |

---

## 五、建议执行顺序

1. **P1（可用性，先行）**：`cli` 端点接入 `KiroRuntimeService.GetFeatureConfiguration` 握手 + `create_response_api` 旗标缓存（盐值已验证：`kiro-feature-config-key-salt-3e9b1d7a`，键 = `sha256(salt+"create_response_api")`，值为 `"create_response"` 即启用）；legacy 路径收到 429 `USER_REQUEST_RATE_EXCEEDED` 时触发旗标 recheck，并把推理操作降级到 `cli-responses` 候选（`supports_auth_kind` 已允许 ApiKey）。验收：被迁移账号不再持续 429；未被迁移账号行为不变。实现时遵守 cli2api 的缓存/失败语义（读失败保持 legacy、不阻断请求）。
2. **P2a**：`cli` 端点模型目录切到 `KiroControlPlaneBearerService.ListAvailableModels`（§B5）：target、UA api 名（`api/kirocontrolplanebearer/0.1.0`）、去掉 `x-amzn-kiro-profile-arn` 头、保留 body 内 profileArn；对 `kiroUpstreamBaseUrl` 本地 mock 场景保留旧 target 开关或兼容探测。
3. **P2b**：UA/SDK 版本常量对齐 2026-12 抓包（§B1）+ 旧 v2 补 `x-amzn-kiro-attempt`/`x-amzn-kiro-fallback`（§B3）。纯字符串/加头，随 P2a 同一 PR 回归。
4. **P3（观察项，无触发不动）**：MCP 迁移 InvokeMCP（§B4）、KiroRuntimeService 对话 wire 迁移（§B2）。触发条件：MCP 通道出现上游收紧证据，或旧对话 wire 出现版本淘汰类错误。
5. **不做**：§四 全表。

每一步都应保持两条既有硬约束：no-op 输入字节不变（现有测试套件继续通过），以及端点候选链的认证类型过滤语义不变（`endpoint/mod.rs:163-202`）。

---

## 附录 A：证据索引

| 结论 | 抓包证据（raw 文件 / parsed idx） | 源码位置 |
|---|---|---|
| v3 头集合/UA | idx 43/72/143 组；`raw\20261225-1432*` | responses.rs:109-123, 224-242 |
| attempt 条件性/max=4 | idx 43（无 attempt）、idx 240（1;max=4） | responses.rs:229 |
| v3 体键序/metadata/reasoning | 全 103 次 body_text；idx 143（KRS） | model/requests/responses.rs:87-116 |
| session-title 形态 | idx 43（metadata + input 首条标题提示词） | —（网关无此场景） |
| KRS v2 wire 全结构 | idx 143 全文（头+体） | cli.rs:155-176（现为旧 wire） |
| 旧 v2 wire | idx 4 全文；websearch_v2 用例 | cli.rs:155-176 |
| GetFeatureConfiguration | idx 38（00079-req → 00080-resp）；盐值验证 8242f5d7… | 无实现 |
| InvokeMCP | idx 40（list）、idx 236（call，profile-arn 头置首） | cli.rs:117-120, 178-197 |
| 模型目录 | idx 2（CB service，body profileArn） | cli.rs:139-153, 199-225；responses.rs:248-267 |
| ListAvailableModels 响应字段 | 同流响应（rateMultiplier/tokenLimits/schema） | responses.rs:183-190 注释 |
| SSE 事件 | `raw\20261225-143215-00092-resp.json` 等 | parser/sse.rs:132-373 |
| community salt/flag | cli2api constants.go:58-59, route.go | — |

## 附录 B：开源实现逐个对照结论

- **caigee-cmd/cli2api v0.8.18**：与抓包最吻合的社区实现；feature flag 机制（含盐值、429 recheck、15min TTL）可直接借鉴；但 metadata 3 键、IDE UA 混用于 CLI、`Accept: text/event-stream` 与抓包 CLI 不符——借鉴其旗标逻辑，不抄其身份串。
- **quorinex/kiro-go `proxy/kiro.go`**：API key → CLI runtime 旧 wire，与 cli.rs 现状同构；无 CreateResponse 支持；其 optout/agent-mode 分支注释与抓包一致。
- **hueyexe/open-kiro `proxy`**：固定 q.us-east-1 + 旧 target（注释自称「real kiro-cli sends all requests to q.…」，与 3.14 抓包不符——该项目基于更老版本观察）；端点 fallback 策略（401/403 立即返回、429 换端点、5xx 重试）与我们 retry_pipeline 思路一致。
- **sunerpy/kiro-provider**：V3 契约文档最完整（native lane/stateless lane 分离、能力矩阵），其「native lane = runtime/v1/responses」与抓包一致；文档确认 CLI 2.21+ 同 host；其 capability 失败即显式报错的设计与我们「不掩盖上游错误」的原则一致。
- **cheaper-inference/OmniRoute PR #20529（kiroV3Protocol）**：**已关闭未合并**，且自述在非 us-east-1、api_key/idc/external-IdP 下不可用、丢失 reasoning 分离——不能作为「社区已验证 v3 全量可行」的证据，仅证明 v3 wire 基本可通。
- **nopperabbo/kiroxy**：UA/target 选择经验（Builder ID 必须走 AmazonQ target、kiro-cli UA 对 Builder ID 被拒）——佐证我们 profileArn/target 规则的价值。
- **decolua/9router PR #5716**：legacy 429 → CreateResponse 回退的又一独立实现，佐证 §B6/P1。
