# 账号目标模型与视觉整轮切换验收

业务冻结提交：`0f283ab9`；工作分支：`feat/forced-account-target-policy-20261205`。两项新能力仅进入 forced-main，main 通用协议、权限、超时、拒答与计费修复已合入。`forced-v0.0.302` 已发布，正式提交 `8074c7dc72f5dc6a56bb55d7c58843e59c1df6e5`；本记录区分冻结二进制、最终 CI 与实际镜像证据。

## 已通过

- 合并后 all-target check；forced 定向回归 121 项；handling_fee 定向回归 29 项。
- 最终账号/视觉矩阵：stream/nonstream × 9 场景，共18格，覆盖账号覆盖、继承全局、仅人工套餐目录存在的型号、明确支持优先、未知目录后备、型号缺失、明确不支持、未配置能力不限、跨模型429重建。
- 矩阵核验出站 wire ID、最终 usage 的 canonical 实际模型、外显模型、调用数、跨模型失败尝试归档，以及稳定会话输入下重试的 conversationId/agentContinuationId 均刷新。
- 流接续错误用例保留拒答400与本地超时504的code/source/status/tags，且只生成一个错误终态。
- 两次早期完整 Linux CI 的 default/no-default/时序三组均通过；早期质量门失败为新代码格式问题，不计作完整通过。新增非流式重试枚举的大成员已装箱修复，未调整 Clippy 基线；最终预验与正式 tag 完整门禁均通过。
- 所有本地 Cargo 共用一个 scoped 批次、单job；批次结束删除自身约2.1GiB target并释放预约。冻结二进制单独保留用于运行时验证，不携带deps/build/incremental。

最终本地冻结二进制：`tmp/forced-account-target-validation/kiro-rs-merged-candidate`，SHA-256：`4fba46da57b6ce93660bca11d6a4d7347819eaf16124b08ce78fc97d7e62de29`。

## 正式发布

- 预验：[47496324689](https://github.com/2ue/kiro.rs/actions/runs/47496324689)，提交 `2c2a0ea3`，frontend/Rust quality、默认特性、无默认特性、时序四项成功。
- 正式发布：[47498355752](https://github.com/2ue/kiro.rs/actions/runs/47498355752)，`forced-v0.0.302` / `8074c7dc`；版本、完整质量矩阵、amd64、arm64 和 manifest 全部成功。默认与无默认各 3582 通过、0 失败、20 忽略，loadtest 各31通过；时序10通过。
- GHCR：`ghcr.io/2ue/kiro-rs-forced:0.0.302`；版本与 `latest` 均为 `sha256:92fb8a4d8e366b39ee7c2f820873840ee3a431c83a075a606455c89777f241e7`。双架构 OCI version/revision 与 tag/Cargo 一致；Docker Hub 同摘要 manifest 推送成功。
- 最终业务冻结后仅增加低影响枚举装箱、自版本和证据；没有更新依赖。最新 main `5d552a98` 与前一 forced301 都是正式发布提交的祖先。
- [运行验收](../account-target-runtime-20261205/README.md)：HTTP/SSE八格、真实 Claude Code CLI Read 双轮、部分输出不重放及按交付计费通过；真实 Free 的 Qwen 文本和 Haiku4.5图片各一次成功。补充突发被夹具入口429限制，未记通过；本轮未验证Haiku5.5真实成功。
- 本地最终资源清单：target、reservation、target process、blocker均0，release gate通过。运行代理的临时二进制复制已清理；本地主冻结候选保留于忽略的 `tmp/forced-account-target-validation/kiro-rs-merged-candidate`，供复核。
- 机器可读结果见 [release-summary.json](release-summary.json)。文档状态更新在 tag 后独立提交，不重发镜像；未升级17机器。

## 行为边界

- 账号 forcedTargetModel 未设置时继承现有全局规则；不自动按价格排序。
- 图片按有序候选整轮切换，不增加隐藏识图调用。只有 textOnlyModels 显式限制图片能力，未设置表示不限。
- 账号未设支持列表沿用不限制语义；候选可要求明确支持；现有有效权限、黑名单、套餐、健康、租约与RPM/并发限制仍生效。
- 已交付文本、思考或有效工具内容后不跨模型重放。基础费用按实际交付；普通完全空回对调用方零费用；配置启用且可信上游原始错误命中的拒答处理费优先，一请求只结算一次；原始上游成本独立保留。
- 本次发布不修改生产 f1 配置或重启生产。Haiku5.5此前真实上游两次429仅说明当时限流，不等于不支持，也不记作已验收成功。

实施契约见 [账号目标与视觉候选](../../../docs/analysis/forced-account-target-policy-20261205.md)，合并取舍见 [记录](../account-target-merge-20261205/decisions.md)。
