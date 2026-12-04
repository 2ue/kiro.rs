# Admin Observability, Routing Model Support, and Config IA

Status: Implemented And Locally Verified

## Scope

This plan covers four related but separable surfaces:

- Usage/log query performance and correctness for request id, model, route, and general search.
- Per-local-credential and per-external-pool supported-model eligibility before dispatch.
- Configurable retry to switch to an untried credential for selected prompt/protocol logic failures after model resolution succeeds.
- Backend capability boundary audit and admin UI information architecture cleanup for body, model, usage, retry, and routing settings.

## Non-Negotiable Requirements

- Existing successful caller-visible API behavior must remain compatible.
- Empty supported-model lists must mean no model restriction.
- Model restrictions must affect dispatch selection before a credential or external pool is called.
- Raw body passthrough must not enter body processing unless an explicitly enabled stage requires it.
- Request id log lookup must be exact and fast; it must not depend on scanning JSON text.
- Model filtering must have the same meaning across memory, Redis, and PgSQL paths.
- Retry-on-prompt-logic-error must be opt-in, bounded, and must not retry an already-tried credential.
- Observability changes must not block the request hot path.
- Full regression must include normal calls, error calls, scheduler selection, external pool raw/normalized behavior, usage records, and UI builds.

## Relationship And Authority

This plan remains authoritative for the exact request-id usage query, supported-model dispatch eligibility, bounded prompt/protocol retry, configuration grouping, and local verification landed in its scope. The [Greenfield AI Gateway plan](../greenfield-ai-gateway/README.md) owns later control-plane boundaries, generated frontend contracts, cross-replica invalidation and target storage contracts.

Greenfield work must preserve the compatibility and dispatch semantics above unless an accepted decision explicitly supersedes them and provides cutover and regression coverage.

## Reading Path

0. [三分支模型目录、命名、展示与计价统一分析](topics/model-catalog-governance.md)：2026-12-04 源码审计与分阶段改造，区分分析和已落地功能。
   - [模型统一的转换、请求与过滤验收合同](topics/model-identity-validation-contract.md)：三分支的调用点风险、正反例和发布门禁。
1. [Usage query performance](topics/usage-query-performance.md)
2. [Model support routing](topics/model-support-routing.md)
3. [Prompt logic retry](topics/prompt-logic-retry.md)
4. [Config and capability information architecture](topics/config-capability-information-architecture.md)
5. [Regression plan](topics/regression-plan.md)
6. [Dashboard 运营统计设计](topics/dashboard-statistics-design.md)
7. [总览页重构：按 Tab 拆分汇总 / 本地账号 / 外部池 / 排行（Implemented，2026-10-02）](topics/overview-redesign-local-external-split-20261002.md)：取代第 6 项中总览、流量、费用 tab 的信息架构
8. [账号列表两层分类](topics/credential-classification.md)
9. [库存身份去重与模型列表交互](topics/inventory-identity-and-model-editing.md)
10. [上游缓存 TTL 与下游 usage 展示分离](topics/upstream-cache-ttl-and-downstream-usage.md)
    - [弹窗、抽屉与二次确认层级](topics/modal-layer-ordering.md)
11. [账号批量操作与库存进度](topics/credential-bulk-actions.md)
12. [外部池账号展示与独立配置](topics/external-pool-account-browser.md)
13. [库存快捷推送与推送进度](topics/inventory-quick-push.md)
14. [Roadmap](roadmap.md)
15. [Historical implementation snapshot](history/implementation-snapshot-2026-07-07.md)
