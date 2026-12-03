# forced 默认思考与可见输出验证

2026-12-03，接已发布 forced-v0.0.287，仅 forced-main。用户要求默认开启思考、支持配置，并授权用本地 FREE 账号样本测试。

新增 `defaultThinkingEnabled=true`、`defaultThinkingDisplay=summarized`。显示策略只补缺失的客户端 display，显式 omitted 保留，forceHideThinking 仍优先。关闭默认启用并选择 model 可恢复旧默认。入口：运行 → 强制模型收敛 → 默认思考。

UI 111 项、TypeScript/Vite 通过；浏览器 7 项通过，覆盖旧配置新默认、三类显示值、保存/刷新、false 保留、390px 和无页面错误。页面原按钮组横向溢出已修为换行。

Rust 格式和 Clippy 738≤849 已通过，定向测试与开发构建进行中。真实账号测试等候临时 19057 实例例外或借用 19023 的选择，尚未进行，不记 PASS。

源账号 235 条均标记 KIRO FREE（210 social、10 IdC、15 API Key）。源凭据不复制到版本库，不输出密钥或完整请求。测试结果和后续发布状态完成后补齐。

全量补充发现旧WebSearch隐藏用例依赖原默认omitted；新默认是summarized，故该隐藏场景现在显式设置defaultThinkingDisplay=omitted，原隐藏断言保持。后续完整CI以该配置后的源码为准。
