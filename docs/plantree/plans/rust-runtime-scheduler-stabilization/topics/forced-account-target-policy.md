# 账号级底层模型与通用视觉候选

状态：已发布 `forced-v0.0.302`；最新契约已实现，无待决策的调度模式。

[实施契约](../../../../analysis/forced-account-target-policy-20261205.md)顶部为当前权威，后文早期支持列表自动兜底仅为调研历史。

账号 `forcedTargetModel` 未设置继承全局；视觉模型候选人工排序，输入能力只明确标记text-only，未设表示不限。可逐候选要求账号明确支持，默认不要求。真实目标始终执行权限、健康、Fast、RPM、并发与租约；已有输出不跨模型重放；实际成本保留，普通完全空回对外零计费。已启用且可信上游命中的拒答处理费优先，跨候选只结算一次。

范围：仅forced-main。完整CI、账号/视觉18格、真实CLI Read双轮、部分输出计费与两次真实Free请求通过；双架构和manifest已发布。见[发布证据](../../../../../feature/evidence/account-target-validation-20261205/README.md)和[运行验收](../../../../../feature/evidence/account-target-runtime-20261205/README.md)。补充突发因夹具限速未完成，本轮不改生产。
