# f1–f5 用户控制思考显示配置

2026-12-03，按会话明确授权在目标机器五个 forced 实例执行运行时配置保存，未发布镜像或重启容器。五实例均为 `0.0.288`。

## 配置与持久化

逐实例 Admin API GET → PUT → GET。思考相关值显式设为：

```json
{"forceHideThinking":false,"extractThinking":true,"forcedModelMapping":{"defaultThinkingEnabled":false,"defaultThinkingDisplay":"model"}}
```

更新保留完整原有模型映射和其他运行配置。比对前后字段，配置无额外差异；`auxiliaryUpstreamRuntime`、`tokenRefreshAdmissionRuntime`为自然变化的只读计数。实际持久化权威是PostgreSQL `runtime_config`，以只读事务、5秒查询超时逐实例核验上述四项。挂载启动JSON未被直接编辑。初次验证曾错误假设API保存会同步启动JSON，随后按实际PG权威修正验证；未为此额外修改磁盘配置。

记录：[配置核验](configuration-result.jsonl)。报告不含连接目标、Admin Key、请求Key或账号内容。

## 实际调用

每实例两次 `/cc/v1/messages`，模型 `claude-haiku-4-5`，`thinking.type=enabled`、预算2048、输出上限4096，分别传 `display=summarized` 与 `display=omitted`。使用公开的三任务最小成本分配题；不索要私密推理指令，不保存响应正文。

10/10 HTTP200。显示组全部有非空thinking块，字符数478–656；隐藏组thinking字符数均0，正常答案文本均非空。详见[只含结构与计数的验证结果](wire-result.jsonl)。该检查证明本轮实际响应行为，不保证所有账号、模型或后续请求都提供思考文本。

缺省仍跟随客户端与外显模型规格；不能关闭思考的外显模型仍沿用0.0.288原有规格行为。未改动调参路由上的自动触发开关。

配置调查使用 `kiro-prod-evidence-audit` 技能的只读证据步骤；写入由本次明确配置授权覆盖该技能只读边界。
