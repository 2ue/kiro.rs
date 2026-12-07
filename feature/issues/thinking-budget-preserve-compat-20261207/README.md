# 保留思考预算时尊重参数兼容开关

`thinkingPolicy.defaults.budgetTokens=preserve` 曾在请求入口无条件关闭
`localRequestCompat.repairThinkingBudget`。因此，修复开关明明开启，
`max_tokens=4096`、`thinking={"type":"enabled","budget_tokens":4096}`
仍然返回 `thinking.budget_tokens must be less than max_tokens`。

保留请求预算现在保留合法参数；非法参数是否修复由已有的兼容开关决定。
上面的请求沿用现有算法修正为预算 4095。缺失、低于最小值和超出上限的预算
也继续使用原有有界修复算法，不引入另一套默认值。极小的 max_tokens 会沿用
现有最小合法组合修复，因此可能被提高到 1025；需要严格拒绝时关闭修复开关。

自定义默认预算、强制开启或关闭思考、显示策略、模型映射和账号调度保持各自
原有优先级。关闭修复后继续严格验证；非法类型、整数溢出和重复 JSON 字段
不会被猜测修正。页面在原开关旁解释这些语义，不增加重复开关。

`thinking_budget_compatibility_with_preserved_defaults_http` 使用本地模拟上游，
覆盖流式与非流式、兼容开关开关两态、合法预算、等值预算、超出 max、
极小 max、缺失预算和错误类型。通过最终响应、实际发送次数与 usage 中的
有效预算和 max 验证整个 HTTP 处理过程，测试不访问真实账号或上游。

该修复同时适用于 main 与 forced-main。F1/F5 的工具过滤、已交付后的残缺工具
JSON、调用取消和真实图片超限分别保留证据，不通过扩权、伪造结果或静默丢图
掩盖这些错误。
