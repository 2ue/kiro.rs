# 账号目标模型与视觉整轮切换验收

业务冻结提交：`0f283ab9`；工作分支：`feat/forced-account-target-policy-20261205`。两项新能力仅进入 forced-main，main 通用协议、权限、超时、拒答与计费修复已合入。本文记录截至冻结时的结果，不把待完成的 CI 或发布记为成功。

## 已通过

- 合并后 all-target check；forced 定向回归 121 项；handling_fee 定向回归 29 项。
- 最终账号/视觉矩阵：stream/nonstream × 9 场景，共18格，覆盖账号覆盖、继承全局、仅人工套餐目录存在的型号、明确支持优先、未知目录后备、型号缺失、明确不支持、未配置能力不限、跨模型429重建。
- 矩阵核验出站 wire ID、最终 usage 的 canonical 实际模型、外显模型、调用数、跨模型失败尝试归档，以及稳定会话输入下重试的 conversationId/agentContinuationId 均刷新。
- 流接续错误用例保留拒答400与本地超时504的code/source/status/tags，且只生成一个错误终态。
- 两次早期完整 Linux CI 的 default/no-default/时序三组均通过；早期质量门失败为新代码格式问题，不计作完整通过。最新质量门已通过格式检查，仍需处理 Clippy 新增警告。
- 所有本地 Cargo 共用一个 scoped 批次、单job；批次结束删除自身约2.1GiB target并释放预约。冻结二进制单独保留用于运行时验证，不携带deps/build/incremental。

最终本地冻结二进制：`tmp/forced-account-target-validation/kiro-rs-merged-candidate`，SHA-256：`4fba46da57b6ce93660bca11d6a4d7347819eaf16124b08ce78fc97d7e62de29`。

## 并行收口

- 运行时验证由独立代理执行：唯一19023实例、真实ClaudeCLI的Read图工具回合、受控上游混合突发与错误恢复、部分输出不重放与usage、至多两次真实Free调用。结果归档至相邻 `account-target-runtime-20261205`。
- 发布代理持有独立 release worktree，合入当前 forced301 与业务冻结，处理 CI 警告后重新验证，再合 forced-main、升版本、推tag、监控双架构与manifest。不得仅以tag存在或镜像任务已启动作为发布成功。
- 发布版本、最终 CI、digest 与完成时间由发布代理在正式成功后补充。

## 行为边界

- 账号 forcedTargetModel 未设置时继承现有全局规则；不自动按价格排序。
- 图片按有序候选整轮切换，不增加隐藏识图调用。只有 textOnlyModels 显式限制图片能力，未设置表示不限。
- 账号未设支持列表沿用不限制语义；候选可要求明确支持；现有有效权限、黑名单、套餐、健康、租约与RPM/并发限制仍生效。
- 已交付文本、思考或有效工具内容后不跨模型重放。基础费用按实际交付；普通完全空回对调用方零费用；配置启用且可信上游原始错误命中的拒答处理费优先，一请求只结算一次；原始上游成本独立保留。
- 本次发布不修改生产 f1 配置或重启生产。Haiku5.5此前真实上游两次429仅说明当时限流，不等于不支持，也不记作已验收成功。

实施契约见 [账号目标与视觉候选](../../../docs/analysis/forced-account-target-policy-20261205.md)，合并取舍见 [记录](../account-target-merge-20261205/decisions.md)。
