# 请求筛查全局范围与单侧风险 fallback

本文对应用户授权的全局范围改造。最终同源码默认/无默认特征全量回归均3541通过、0失败，UI 120项测试和生产构建/浏览器保存通过，Rust独立审查已批准。版本308元数据单独核验后进入发布流程；此文档不表示已推送发布标签或部署K1。详细收据见 [verification.md](verification.md)，发布步骤见 [release-preparation.md](release-preparation.md)。

## 行为与配置

`requestScreening.globalPolicy` 包含四个独立布尔值：

```json
{
  "enabled": true,
  "localPoolEnabled": true,
  "externalPoolEnabled": false,
  "riskFallbackEnabled": true
}
```

以上表示仅检查本地账号，真实拦截后可尝试同一路由原来就允许的外部池。切换“外部池检查”为开且关闭本地检查，则行为对称。总开关关闭，或两侧都未选择时，不执行本机内容规则、推理提取检查和会话风险动作；已保存的规则动作、账号状态和会话记录保留。独立上游处理费、真实账号健康限制仍由各自配置控制。

| 全局范围 | 规则仅记录 | 规则拦截 | 风险 fallback |
| --- | --- | --- | --- |
| 关闭 / 无受检侧 | 不执行本机内容检查 | 不执行本机内容检查 | 不可开启 |
| 仅本地 | 继续本地调度 | 拒绝或转外部池 | 可开启，遵从原路由许可 |
| 仅外部池 | 继续外部池调度 | 拒绝或转本地 | 可开启，遵从原路由许可 |
| 两侧都检查 | 继续原调度 | 拒绝 | 不可开启 |

规则动作依然独立：仅记录不触发风险转池或新会话封控；规则关闭不参与检查。两侧都检查不能把“仅记录”写死成拒绝。旧 `external_only` 动作值在旧策略模式继续沿用原语义；显式配置新全局范围后按拦截事实处理，方向由单侧范围和通用 fallback 决定，不再新增逐规则方向开关。

风险转移发生在真实选号之后、发送之前的 gate，重试和最终发送边界仍执行相同请求策略。A 因确认风险转 B 后，这次请求永久禁止回 A；B 可以按原规则等待或重试，同侧换号不属于跨池 fallback。B 耗尽时按真实限流、容量或超时原因结束，不能再把风险请求交还 A。普通技术 B→A 尚未建立风险锁，A 随后确认风险时可在合法配置下转回 B，再禁止 A。

路由硬许可、池/模型资格、实时账号停用、重试次数、请求总预算、排队和取消约束都继续生效。总范围中的“两侧”不能因某一路由只允许一侧而自动解释为“单侧可风险转池”。审核存储故障与确认违规分开，不记用户违规；是否可技术转池遵从原可用性合同。

已公开响应头或 SSE、已交付内容/工具事件或执行服务端工具副作用后，不新增跨侧重放。终止错误、搜索/调用次数、原上游失败证据、一次最终用量与独立费用应分别保留；成功 fallback 返回普通成功，不附加中间风险拒绝壳。

## 升级与编辑

- 新安装的显式全局策略默认关闭。
- 老配置缺少 `globalPolicy` 时仍是 Legacy，并不表示关闭；升级和保存无关设置不能插入默认关闭对象。
- 管理页面显示当前兼容模式，点击“配置全局范围”只建立初始关闭草稿，保存后才生效。
- 更新 namespace 和嵌套字段以实际存在性合并；省略字段保留已有值。显式 `null` 应拒绝，不能静默重置或当省略成功。
- 显式策略持久化应包含四个开关，支持 `schemaVersion: 2`。从单侧切到关闭、无受检侧或两侧时，页面原子关闭无效 fallback。
- 本地试测仅计算规则条件，不代替实际选号、会话保护和完整调度验证。

## 源码与验证路径

| 内容 | 路径 |
| --- | --- |
| 配置、兼容和更新合并 | `src/model/request_screening.rs`、`src/admin/types.rs`、`src/admin/service.rs` |
| 请求共享策略与 typed control | `src/anthropic/pool_screening.rs`、`src/anthropic/inference_attempt_budget.rs` |
| 入口、内外调度和流边界 | `src/anthropic/handlers/request_entry.rs`、`src/anthropic/handlers.rs`、`src/kiro/provider.rs`、`src/external_pool.rs`、`src/external_pool/early_commit.rs` |
| 页面与兼容辅助 | `ui/src/features/runtime/request-screening-section.tsx`、`ui/src/lib/request-screening-policy.ts`、`ui/src/features/runtime/runtime-page.tsx` |
| UI语义测试 | `ui/tests/request-screening-policy.test.ts` |
| 部署机完整设计与验证证据 | `/root/ops/kiro-pool-screening-research-20261206/` |
| 独立调度审查 | `/root/ops/kiro-pool-screening-research-20261206/independent-pool-scope-audit/` |
| 持续监控与任务台账 | `/root/ops/lanjie-k1-supervision-20261206/` |

参考仓库为当前工作树所关联的 kiro.rs 仓库。lanjie 代码与规则治理主线在 `git@github.com:yyssp/sub2api-kiro.git`，本机路径 `/root/code/sub2pai-kiro/`。业务凭据、用户原文和私有回滚材料留在 ops 受限目录，不进入公开仓库。
