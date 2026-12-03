# 思考文本输出与索取拦截验证

日期：2026-12-03。main 基线 `ed9e7b3b`、forced-main 基线 `d20a4195`，本轮未提交工作树；源码身份见 [source-hashes.json](source-hashes.json)。

## 功能合同

- `forceHideThinking=false`：旧行为。开启后客户端 `display:summarized` 不能恢复思考文本；本地及外部池流/非流清空结构化 thinking，过滤正文开头的 `<thinking>` / `<think>` 兼容格式，保留签名、opaque redacted、答案、工具及上游 usage。
- `reasoningExtractionGuard={enabled:false,mode:explicit}`：默认关闭。开启后只检查当前最后一条 user 消息的 text，在 raw 外部池分流前拒绝明确索取，HTTP 403 / permission_error；独立记录 `reasoning_extraction_blocked` 和模式。扩展标准另识别“完整推理过程/your thought process”等表达。
- 否定、概念讨论、工程实现讨论、Markdown 代码/引用、历史及工具结果均有放行回归。规则不承担任意自然语言改写和全部语言的语义识别；普通答案中的解释步骤不由输出字段过滤器删除。

## 验证方法

两分支使用 Rust 1.92.0，所有 Cargo 由 `feature/tests/run-cargo-scoped.sh` 管理独立 target、磁盘预留和退出清理，dev/test debug info 关闭，最多 3 个编译 job。执行：

```bash
cargo test --locked --bin kiro-rs reasoning_guard -- --nocapture
cargo test --locked --bin kiro-rs reasoning_policy -- --nocapture
cargo test --locked --bin kiro-rs force_hide_thinking -- --nocapture
cargo test --locked --bin kiro-rs forced_xml_filter -- --nocapture
cargo test --locked --bin kiro-rs thinking_display -- --nocapture
cargo test --locked --bin kiro-rs request_rejection -- --nocapture
cargo build --locked --bin kiro-rs
```

- 入口矩阵：五类路由 × Messages / Chat Completions / Responses × stream 开关 × 拒绝开关，共 60 个组合。以无 provider 的真实 Axum router 证明拒绝发生在上游选择前。
- 本地 fake EventStream：强制开关 × 流式开关，客户端显式 summarized 且整理关闭，验证思考文本隐藏、正常答案及原签名仍在。
- 外部池：raw/normalized 非流式、SSE CRLF 事件及拆分 XML delta；保留 tool_use/redacted/signature/usage。UTF-8、大量思考、未闭合标签和字面 XML 说明单独回归。
- Admin：旧配置默认值、配置序列化、更新字段省略/false、非法模式及独立审计路径。
- 前端：两分支 TypeScript + Vite 构建、各 108 项 Node 业务测试；真实 Chrome + 完全本地模拟 API 检查开关独立保存、扩展/明确标准、刷新恢复、旧字段缺省与 390px 布局。浏览器结果见 [main](main-browser.json)、[forced](forced-browser.json)，复现脚本见 [browser-check.cjs](browser-check.cjs)。

两分支最终各 **27 个不同 Rust 用例通过**（29 次执行，含 3 项签名/工具续接精确回归），开发二进制构建与启动帮助检查通过；`cargo fmt --all -- --check` 和 diff 检查通过。结果、二进制 SHA 与清理状态见 [validation-summary.json](validation-summary.json)，详细 [main Rust](main-rust.log)、[forced Rust](forced-rust.log)、[main 兼容](main-compatibility.log)、[forced 兼容](forced-compatibility.log)。早期工具链调用、模块可见性、测试必填字段以及构建过程中分支文件暂态产生的失败不算通过；本目录只保留最终冻结源码验证。

## 运行环境边界

本轮未修改生产或真实账号；协议测试使用进程内 Axum app 和临时 fake upstream。指定 `127.0.0.1:19023` 当前由另一 checkout 的既有会话持有，命令为旧候选二进制、工作目录与本轮不同；未替换、重启或改变其持久配置。因此没有把真实 Claude CLI / C1 在线服务验证记为本轮通过。完整 Rust 全量、release/TLS 全矩阵与发布门禁也不以这些定向结果替代。

本轮 Cargo target 与 reservation 均已由 wrapper 清理；临时 UI preview 两个端口均停止。冻结二进制及测试二进制在记录 SHA 后删除；未清理其他会话资源。
