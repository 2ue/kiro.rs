# 思考文本输出与索取拦截

状态：已发布 v0.0.277 / forced-v0.0.287，2026-12-03；未部署生产。

## 已确认目标与实现边界

- `forceHideThinking` 默认 false；开启后模型继续推理，服务端清空响应的可读 thinking，客户端 `display: summarized` 不能覆盖。覆盖本地、外部池、流式、非流式及复用 Messages 链路的 Chat Completions / Responses。保留工具续接需要的签名和 opaque redacted 数据，不改上游成本与 token 计数。
- `reasoningExtractionGuard` 独立控制入站拒绝，默认 `{enabled:false, mode:"explicit"}`。在外部池 raw 分流、模型调度和上游发送前检查，命中返回 HTTP 403 / permission_error，记录独立 `reasoning_extraction_blocked` 原因及模式，不另存命中正文，不永久封禁 Key 或账号。
- `explicit` 要求直接索取动作与明确内部目标同时出现，覆盖中文思维链/内部思考及英文 chain of thought/private reasoning 等。`extended` 加入完整推理过程、your thought process 等表达，代价是更高误判率；后台明确提示。
- 仅检查当前最后一条 user 消息的 text；不检查 system、历史 assistant/user、图片、工具定义和 tool_result。忽略 Markdown fenced code、行引用、反引号、双引号/中文引号内容；否定指令、概念讨论和普通解题步骤放行。检测为确定性规则，不调用另一个模型，不宣称识别任意改写或所有语言。
- 两个开关独立：仅隐藏时正常回答并过滤；仅拦截时拒绝明确索取；两个均关闭保留现有行为。“整理思考内容”不是强制隐藏开关。
- 不扩展到采集频率识别、自动封号、调价或生产部署。已有 k1 空回证据及未完成的历史发布事务不并入本功能。

## 验收与交接

1. 旧配置缺字段正常加载且两个开关关闭；Admin 读取/更新和审计、UI 保存/刷新、模式切换一致。
2. 本地及外部 raw/normalized 的流/非流均隐藏结构化 thinking，正文与工具参数保留、签名可续接；客户端 display 不能覆盖；开关关闭保留原输出。
3. 入站拒绝矩阵覆盖所有入口和流/非流，尚未选择上游就拒绝；拒绝记录零上游消耗，并按现有入口拒绝记录流程结算。
4. 中文/英文动作、否定、引用、代码、讨论、历史、工具结果、文本块拆分及模式差异均回归。
5. 完成两分支 Rust/前端构建测试、真实 Claude CLI 兼容检查，证据记录实际执行结果及清理，不借用历史 CI 作为本次通过证明。

两分支各 27 个不同 Rust 用例、108 项前端测试、开发二进制构建、格式和真实浏览器模拟 API 检查通过。完整 Rust/TLS/release 与真实 CLI 门未计为通过；指定在线实例由另一 checkout 会话持有，本轮未替换。详见[验证证据](../../../../../feature/evidence/reasoning-policy-20261203/README.md)。回退为关闭两个开关；已经开始输出的响应继续使用冻结的输出策略，后续新请求读取新配置。

发布与完整门禁：[最终发布证据](../../../../../feature/evidence/request-screening-release-20261203/README.md)。真实Claude CLI未计为本次通过；Linux完整Rust/TLS/存储/release已通过。
