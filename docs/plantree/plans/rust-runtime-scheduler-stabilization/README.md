# Rust Runtime Scheduler Stabilization

Role: 当前 Rust 项目的运行时、调度、外部池、thinking signature 和验证门禁稳定化计划

Status: `In Progress`

Current phase: `external-pool quality-aware scheduling focused-validated / Claude Code-Kiro interop P0 focused + isolated-real normal/alias validated / endpoint-Region-version lifecycle focused validation / scheduler architecture and signature blockers open`

Last reviewed: 2026-11-11 Asia/Shanghai

Authority:

- 本 plan 是当前 Rust 仓库继续修复、测试、发版的短期执行入口。
- 它不取代长期 [Greenfield AI Gateway](../greenfield-ai-gateway/README.md) 目标架构；greenfield 是长期参考，本 plan 处理现有 Rust 服务的生产稳定性。
- 具体问题证据仍保留在 `feature/issues` 和 `feature/evidence`；本 plan 只维护当前路线、未完成项、决策和验收。

## Reading path

1. [Roadmap](roadmap.md)
2. [Implementation status](implementation-status.md)
3. Topics:
   - [forced 多模型目标](topics/forced-multi-model-targets.md)
   - [独立于账号库存的价格目录](topics/account-independent-pricing.md)
   - [同账号模型目录对比诊断](topics/model-access-diagnostics.md)
   - [请求筛查转移、审计与统一思考策略](topics/screening-routing-and-thinking-policy.md)
   - [思考文本输出与索取拦截](topics/reasoning-output-policy.md)
   - [拒答账号保护与模型目录复核](topics/refusal-account-health.md)
   - [本地重试健康交接与共享等待预算](topics/local-retry-health-handoff.md)
   - [外部池与本地凭证调度](topics/external-pool-local-first-scheduler.md)
   - [本地账号与外部池路由并发场景](topics/local-external-route-concurrency-scenarios-20260925.md)
   - [按请求 API Key 独立并发管理](topics/per-key-request-admission-management.md)
   - [整体调度架构优化](topics/route-planner-capacity-ledger.md)
   - [统一调度目标契约、状态机与验证方案](topics/scheduler-target-state-machine-and-test-contract.md)
   - [当前目标符合度矩阵](topics/scheduler-target-compliance-matrix.md)
   - [持续调度验证方案](topics/sustained-scheduling-validation.md)
   - [外部池流式首语义输出前错误恢复](topics/external-pool-stream-pre-output-retry-20260806.md)
   - [外部账号质量感知调度方案](topics/external-pool-quality-aware-scheduling.md)
   - [质量感知调度实现进度](topics/quality-aware-scheduling-progress.md)
   - [质量感知调度总览](topics/quality-aware-scheduling-summary.md)
   - [质量感知调度测试矩阵](topics/quality-aware-scheduling-test-matrix.md)
   - [Thinking signature 协议安全](topics/thinking-signature-protocol-safety.md)
   - [库存推池后的可见性与进度](topics/inventory-push-visibility-and-progress.md)
   - [历史 thinking 与 safeguards 协议修复](../../../analysis/safeguards-thinking-history-protocol-20261201.md)
   - [空回按场景恢复策略](topics/empty-response-recovery-policy.md)
   - [空回计费紧急修复](../../../analysis/empty-response-billing-hotfix-20261201.md)
   - [空回分类、统一恢复策略、账号保护与计费](topics/empty-response-policy-and-billing.md)
   - [生产 Thinking Signature 错误审计 2026-09-28](topics/production-thinking-signature-error-20260928.md)
   - [sub2api-kiro 协议互转优化执行计划](topics/sub2api-kiro-protocol-interop-optimization.md)
   - [OpenAI 官方协议与 Kiro 协议互转改造方案](topics/openai-kiro-protocol-interop-refactor-plan.md)
   - [服务问题审计与并发积压因果](topics/service-audit-and-backlog-causality.md)
   - [闲置账号后台 Token 主动刷新](topics/background-token-refresh.md)
   - [端点轮换与 Kiro 客户端版本生命周期设计](topics/endpoint-rotation-and-client-version-lifecycle.md)
   - [导入账号标签属性](topics/credential-import-tags.md)
   - [账号级 rawUsage 记录依据](topics/upstream-raw-usage-accounting.md)
   - [模型目录与价格来源](topics/model-catalog-and-pricing-sources.md)
   - [账号模型白名单与黑名单](topics/account-model-filter-modes.md)
   - [Fable 协议兼容及上游/fork 对照](../../../analysis/fable-protocol-compatibility-20261123.md)：已校对，官方按现有 Kiro 合同开放后可沿用目录发现与转换链路，无需预先添加专项改造。
   - [官方 Claude Code / Anthropic 与 Kiro 协议互操作审计](topics/official-claude-code-kiro-protocol-audit-20260928.md)
   - [验证与发版门禁](topics/validation-and-release-gates.md)
4. Decisions:
   - [Decision 001：本地账号与外部池统一调度目标契约](decisions/001-local-external-scheduler-target-contract.md)
5. Indexes:
   - [项目文档处置索引](indexes/document-disposition.md)
   - [Issue status governance](indexes/issue-status-governance.md)
6. History:
   - [Evidence index](history/evidence-index.md)

当前新增：[可编辑请求筛查规则](topics/request-screening-rules.md)。

当前新增：[forced默认思考与显示](topics/forced-thinking-defaults.md)。

已发布 forced-v0.0.302：[账号目标与有序图片路由](topics/forced-account-fallback-vision.md)。

当前新增：[现网请求筛查与规则分析](../../../analysis/k1-request-screening-analysis-20261203.md)。

当前新增：[可编辑请求筛查规则](topics/request-screening-rules.md)。

## Scope

In scope:

- 本地凭证调度、并发、RPM、Redis scheduler degraded、capacity semantics。
- 外部池 direct、local-first fallback、capacity wait、cooldown、internal failover、local rescue。
- RoutePlanner / RoutePlan / CapacityLedger / RouteExecutor 状态机设计。
- Thinking/reasoning signature、redacted thinking、payload guard、sanitizer、retry。
- 当前实现中的 Thinking Signature 后 Too-Long 修复，见
  [专项计划](topics/thinking-signature-too-long-remediation-20260928.md)。
- 真实 Claude Code CLI、load/chaos、PgSQL/Redis 故障域、usage/dashboard 非阻塞验证。
- 项目文档按当前事实重新分类、迁移和归档。

Out of scope:

- 不在本 plan 中启动 greenfield 重写。
- 不删除旧文档；删除需要单独 disposition 审计。
- 不把旧 evidence 改写成当前事实。
- 不对生产做压测。

## Current active problems

| Problem | Status | Owning topic |
| --- | --- | --- |
| 外部池开启影响本地凭证热路径 | Hot-path fixed; strategy/chaos follow-up open | [External pool local-first scheduler](topics/external-pool-local-first-scheduler.md) |
| 请求 API Key 只有独立状态、没有独立配置；需保留旧 Key 兼容 | Implemented and locally verified; `v0.0.172` tag pushed; Docker publish workflow in progress | [Per-key request admission management](topics/per-key-request-admission-management.md) |
| 外部池流式首语义输出前 error/空回不会换池 | Focused implementation, normal routing/output rerun, frozen Claude CLI and L3-L5 load/chaos gates passed; production rollout observation pending | [External pool stream pre-output retry](topics/external-pool-stream-pre-output-retry-20260806.md), [Stream terminal errors and precommit retry](../../../../feature/issues/stream-terminal-errors-and-precommit-retry.md) |
| 调度模式分散、无法统一解释 route/fallback/rescue | Open design | [Route planner and capacity ledger](topics/route-planner-capacity-ledger.md) |
| thinking signature / redacted thinking / payload guard 风险 | Open blocker | [Thinking signature protocol safety](topics/thinking-signature-protocol-safety.md) |
| 生产 `THINKING_SIGNATURE_INVALID`、stream read error、retry 后 too-long 归因 | Completed read-only audits; retry-state-machine, observability and protocol follow-ups open | [Production Thinking Signature audit](topics/production-thinking-signature-error-20260928.md) |
| Claude Code / Kiro reasoning 400 与入口拒绝记录 `model=unknown`、内容/诊断缺失 | Audit complete; the thinking compatibility tags are now the per-route injection item `thinkingControls`, verified with real Claude Code CLI; release/deploy validation pending | [Official Claude Code / Anthropic 与 Kiro protocol audit](topics/official-claude-code-kiro-protocol-audit-20260928.md) |
| OpenAI 官方 Chat/Responses ↔ Kiro 协议互转入口缺失 | Planning only; current service exposes Anthropic Messages routes and has no `/v1/chat/completions` or `/v1/responses` | [OpenAI/Kiro protocol interop refactor plan](topics/openai-kiro-protocol-interop-refactor-plan.md) |
| 端点/Region 轮换与 Kiro 客户端版本生命周期 | Implemented; FREE real-upstream matrix verified on 2026-11-11 (endpoints, Portal usage, WebSearch, version lifecycle, PostgreSQL CAS) and capture schema diff added | [端点轮换与 Kiro 客户端版本生命周期设计](topics/endpoint-rotation-and-client-version-lifecycle.md) |
| 真实 CLI / load chaos / release gates 未全量闭环 | Open validation | [Validation and release gates](topics/validation-and-release-gates.md) |
| 项目文档状态漂移、旧分析未归档 | In progress | [Document disposition](indexes/document-disposition.md) |
| 本地账号 WebSearch/tools/image Wave 1 | WebSearch and tool parsing focused verified; image/model/multi-tool-history follow-up open | [Current issue status index](../../../../feature/issues/current-issue-status-index-20260731.md), [analysis priority queue](../../../../feature/issues/issue-analysis-priority-queue-20260731.md) |
| issue 状态、索引和 plan-tree 状态容易漂移 | In progress | [Issue status governance](indexes/issue-status-governance.md), [current issue status index](../../../../feature/issues/current-issue-status-index-20260731.md), [analysis priority queue](../../../../feature/issues/issue-analysis-priority-queue-20260731.md) |

已发布 forced-v0.0.302：[账号级目标模型与视觉账号资格](topics/forced-account-target-policy.md)。
