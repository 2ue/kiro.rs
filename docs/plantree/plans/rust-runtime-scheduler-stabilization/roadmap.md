# Roadmap

2026-12-04 已本地实现：[forced 多模型目标](topics/forced-multi-model-targets.md)，全局可配置目标选择及非 Claude ID 保留；Rust 109、UI 115、构建和 mock 浏览器通过，真实 CLI/上游未验证。

Last reviewed: 2026-11-28 Asia/Shanghai

## 当前追加

- Released：[账号级底层目标模型与视觉账号资格](topics/forced-account-target-policy.md)，2026-12-05 `forced-v0.0.302` 已发布；账号目标未设继承全局，完整CI、CLI及双架构manifest核验通过。

- Released：[有序图片整轮切换](topics/forced-account-fallback-vision.md)，与账号目标同批发布 `forced-v0.0.302`；候选人工排序，图片保留，部分输出不重放；见[发布证据](../../../../feature/evidence/account-target-validation-20261205/README.md)。

- Released：[独立于账号库存的价格目录](topics/account-independent-pricing.md)，v0.0.280 / forced-v0.0.291 / claude-v1.0.22完整CI及双架构镜像发布通过；main并行v0.0.281保留修复并接管latest，见[发布证据](../../../../feature/evidence/account-independent-pricing-20261204/release.md)。

- Implemented / release in progress：[同账号模型目录对比诊断](topics/model-access-diagnostics.md)，吸收社区来源对照、完整分页与失败保留成功目录；不自动改变账号状态或生产推理路由。

## Done

- 2026-12-03：[可编辑请求筛查规则](topics/request-screening-rules.md)与思考策略已发布v0.0.277 / forced-v0.0.287；两条完整Linux质量门、UI109、浏览器12、双架构镜像及版本冒烟通过，详见[发布证据](../../../../feature/evidence/request-screening-release-20261203/README.md)。后续forced默认思考配置另计。

- [本地重试健康交接与共享等待预算](topics/local-retry-health-handoff.md)：保留正常首次调度，只读 k1 取证，本地实现、HTTP54/54、CLI3/3、15min持续负载23,664/23,664完成，未发布。

- Account model allowlist/denylist modes: mutually exclusive account policies, single/batch editors,
  system catalog choices, bounded cache and coalesced batch dispatch notifications released in
  `v0.0.264`, `forced-v0.0.273`, and independently ported `claude-v1.0.17`.
  See [contract](topics/account-model-filter-modes.md) and [evidence](../../../../feature/evidence/account-model-filter-modes-20261123.md).

- Account-level raw usage accounting: all three modes persist both `rawUsage` and
  `rawCostUsage`; the default remains `legacy_max`. Main `v0.0.263`, forced
  `forced-v0.0.272`, and independently ported `claude-v1.0.16` passed full quality
  gates and published amd64/arm64 manifests. See [contract and release evidence](topics/upstream-raw-usage-accounting.md).

- Model catalog and pricing source separation: Kiro capability discovery remains independent
  from Claude/LiteLLM pricing; base prices and manual overrides persist in separate tables,
  legacy manual rows migrate idempotently, and deleting an override restores the latest base
  price. Admin exposes dynamic Kiro models without exact prices and a separate manual pricing
  workflow. On 2026-11-15, pricing `24/24`, isolated PostgreSQL migration/persistence/schema
  `3/3`, default and no-default Rust suites each `3206 passed / 18 ignored`, Clippy baseline,
  release build, artifact inventory, formatting and UI production build passed. The Claude CLI
  smoke reached the designated local service but was rejected with `401 Invalid API key`, so
  live model response behavior remains unverified. See
  [model catalog and pricing sources](topics/model-catalog-and-pricing-sources.md).

- Per-request API Key admission management: managed Key list and per-Key RPM,
  concurrency, queue size and timeout now use digest-keyed independent admission
  state. Legacy `apiKey`/`apiKeys` and `requestApiKey` primary response remain
  compatible; runtime policy publication is atomic, queued waiters are woken on
  updates, and stale file config cannot resurrect a removed managed Key. Default
  and no-default Rust suites, targeted two-key/queue/instance-scope tests, both
  UI builds, Clippy baseline, release build and inventory passed. Per-key
  admission is per process; local/external dispatch capacity remains shared.
  Work commit `f12dc91` and release bump `9021f7c` are on `main`, with annotated
  tag `v0.0.172` pushed; Docker image workflow #228 is still pending completion.
  See [implementation plan](topics/per-key-request-admission-management.md)
  and [verification evidence](../../../../feature/evidence/per-key-request-admission-management-20260925.md).

- External pool local-route hot path moved to cached/no-wait gates.
- Raw preflight route gate moved to cached/no-wait.
- Raw direct external no longer filters candidates by “请求正文模式”; it still performs a
  lightweight model-compatible external-pool availability check before entering the direct
  path, and the authoritative pool/lease check remains in the send loop.
- New real local PgSQL/Redis integration tests added for cached external availability:
  - cold cache + locked PgSQL + 128 concurrent local gates return fast;
  - warmed cache respects available/full/released external runtime capacity.
- Current active TODOs migrated from `feature/todo` into this plan's topics.
- Route-policy config authority focused pass: built-in `/v1`、`/cc`、`/ha`、`/na` routes remain fixed entrypoints, but cache, usage, prompt injection, external-pool route rules, and cache namespace now resolve from runtime configuration. Full Rust all-targets, UI/admin-ui build, docs contract, prompt parity/independence, and diff checks passed; live reload/browser/production gates remain post-focused follow-up.
- External-pool body-mode/model routing P0 and protocol compatibility fix: candidate selection no longer filters by “请求正文模式”; Raw routes can reselect a standard-processing pool when the body is parseable, and missing `anthropic-version` defaults to `2023-06-01`.
- External-pool retry mechanics phase: “外部池最多尝试” is independent from “同池重试次数”; “跨池重试状态码”, “网络错误跨池重试”, “协议错误跨池重试”, “同池重试状态码” and “同池重试间隔” are configurable; Admin and both UIs expose “清除冷却”. The old conclusion that ordinary consecutive failures should escalate into pool-level long cooldown is superseded by the 2026-08-05 HA target.
- External-pool local-rescue boundary refinement: only a local-first request that entered the
  external pool because of a local capacity/attempt-preservation condition may perform one
  bounded local rescue, and only after a fresh local `Ready` state with remaining dispatchable
  capacity is observed. Direct external and terminal local-unavailable states never silently
  return to local credentials. Capacity recovery, zero-capacity and attempt-budget matrices
  passed through scoped Cargo.
- Redis scheduler/usage joint-fault and external-pool priority recovery validation: the initial
  75ms boundary failure was diagnosed as non-deterministic local test scheduling pressure, not a
  reproducible production hot-path amplification. After test diagnostics were strengthened,
  three complete outer rounds passed (`24/24` exact); no deadline relaxation was made.
- External-pool HA scheduler P0 root cause fix: self-originated Redis mutation events no longer
  clear the current process's freshly merged authoritative snapshot. Three real HTTP baseline
  rounds, 256-concurrency/1800-RPM sustained traffic, external-direct boundary, isolated storage
  regression and full Rust gates passed; released as `v0.0.133` through GitHub Actions
  `Publish Docker Images #164`. See [专项证据](../../../../feature/evidence/external-pool-ha-scheduler-validation-20260805.md).
- External-pool stream pre-output retry focused implementation: external stream 2xx now buffers
  protocol-only SSE before downstream commit and can retry another external pool on pre-output
  error event, read error, idle timeout or EOF. Global/per-pool config, PostgreSQL/admin/UI wiring,
  fake-upstream HTTP recovery, normal stream/non-stream output, external direct stream/non-stream,
  local-first fallback/rescue classifier and route config authority regressions passed; the
  user-requested 2026-08-07 rerun repeated the core scheduler/output matrix with
  `cargo +1.92.0` and reran Rust/UI/docs/artifact gates. Final frozen candidate gates also passed:
  Claude CLI `2.1.221` bare `20/20`, long-session `110 turns`, thinking-wire rerun `60/60`, L3
  `9/9`, L4 `12/12`, and L5 `900s` soak `6820/6820` with `300s` idle RSS/FD recovery. Production
  observation remains open. See
  [focused validation](../../../../feature/evidence/external-pool-stream-pre-output-retry-validation-20260806.md).
- External-pool passive quality-aware scheduling: real request success/failure samples are
  recorded in Redis with atomic EWMA updates, same-priority quality scoring uses Top-K weighted
  selection, probation/probe/recovery state is bounded and observable, and the master switch
  defaults **off** with an exact legacy-selection fallback. Ordinary transient failures do not
  enter pool hard cooldown; quality writes use an isolated Redis manager with a bounded task cap;
  probation uses the current request's full path/model-eligible cohort; and no-sample cold starts
  preserve legacy load selection. Selector invariant failure now returns bounded 503 instead of
  spinning. Focused quality tests pass; current production coordinator/Redis contention remains
  an evidence/observation follow-up.
- Source-verified scheduler architecture analysis: the current local-account/external-pool
  request chain, normal and exceptional transitions, queue/capacity/cooldown/retry semantics,
  fallback/rescue boundaries, `sub2api` comparison, configuration regrouping and target
  validation matrix are recorded in the owning issue document. This is a planning artifact;
  no runtime implementation is implied.
- Target scheduler contract and compliance records are now durable planning artifacts:
  - [Decision 001](decisions/001-local-external-scheduler-target-contract.md) separates
    user-confirmed hard boundaries from implementation parameters that still require
    confirmation.
  - [Unified target state machine and test contract](topics/scheduler-target-state-machine-and-test-contract.md)
    records the source-verified route modes, allowed/forbidden transitions, error actions,
    shared deadline/attempt requirements, health-aware priority behavior, page-field semantics
    and real sustained fake-upstream validation matrix.
  - [Current compliance matrix](topics/scheduler-target-compliance-matrix.md) explicitly
    marks focused evidence, structural non-conformance and sustained-validation gaps.
  - [Sustained scheduling validation](topics/sustained-scheduling-validation.md) defines
    isolated L0-L5 testing, fake upstream behavior, multi-instance races, soak metrics and
    no-go conditions.
- Service audit and backlog remediation (2026-09-25): audit items 1-6 and 8 were assessed
  with item 7 explicitly excluded. The confirmed hot-path Redis queue lease bridge now awaits
  asynchronously; Admin key propagation is shared across runtime-config reload paths; Admin
  authentication is fail-closed for empty keys; and optional credential-dispatch/upstream-header
  timing fields were added without changing request limits. Full default/no-default Rust,
  release, Clippy, format, diff and artifact gates passed. Frozen L3 passed `9/9`; three
  fresh-database low-capacity HTTP runs proved that valid long streams are not cut off,
  queued normal requests complete after natural release, and cancellation does not leak an
  upstream request. Production root-cause attribution remains pending redacted config and
  request-timeline evidence. See [evidence](../../../../feature/evidence/service-audit-backlog-remediation-20260924.md).

## Done (2026-12-03)

- [思考文本输出与索取拦截](topics/reasoning-output-policy.md)：main、forced-main 已实现两个默认关闭的独立开关及明确/扩展标准，各 27 个 Rust 用例、108 项 UI 测试、开发构建和浏览器验证通过。[证据](../../../../feature/evidence/reasoning-policy-20261203/README.md)。尚未提交或发布；真实 CLI、全量及 release 门独立列为验证缺口。

## In Progress

- 2026-12-03：[forced思考与显示可配置](topics/forced-thinking-defaults.md)已发布forced-v0.0.288，默认跟随；完整门禁与双架构镜像通过。main按模型双三态和统一页按后续指令推进。



- 2026-12-01：基于最新 `origin/main` 0.0.273 / `ff4525f4`，在独立 worktree 实施
  [空回策略与计费](topics/empty-response-policy-and-billing.md)。证据覆盖一小时 usage、
  多类抓包、生产源码和社区实际修复；用户提供的 ID 仅是代表样本。
  按最新授权优先修复计费并发布，协议、场景重试、账号健康分补丁；每批合main，
  再合forced-main核对差异并独立发布。生产部署与源码/镜像发布分开记录。

- Endpoint/Region/Kiro version lifecycle implementation is landed in the dirty tree. Focused
  version tests (`15/15`), full Rust (`3023 passed / 0 failed / 18 ignored`), and both UI
  builds passed. Same-account endpoint fallback covers inference, models and MCP;
  bounded Region candidates cover inference, models, MCP, Profile discovery and REST usage;
  Portal usage remains on its Portal host, overage writes remain single-region, and routine
  auth refresh remains on auth Region. The MCP 400 root cause was the missing Builder ID/IdC
  placeholder `x-amzn-kiro-profile-arn`: official FREE IdC A/B returned 400 without it and
  200 with it; code now supplies it. Fail-fast applies only to remaining protocol 400 errors.
  Version check/apply/pin/rollback state is persisted with generation CAS and Redis reload;
  automatic checks only discover candidate and never change active or roll it back. 2026-11-11
  FREE real-upstream validation covered every registered endpoint, Portal usage, WebSearch and
  the version lifecycle, and fixed six protocol defects found there (topic §13). Official
  desktop-client wire capture stays out of scope. Inference and MCP already take one runtime-config snapshot at logical request
  entry and clone it across credential attempts; keep this contract covered by tests.
  See [endpoint/version topic](topics/endpoint-rotation-and-client-version-lifecycle.md).

- Thinking Signature 后 Too-Long 修复：已完成 provider terminal reason 保留、handler
  公共 too-long 分类和派生 body guard 基线修复；fake upstream 11 项 focused test
  通过。真实上游低并发复现、修复后二进制验证和发布门禁待完成。详见
  [修复计划](topics/thinking-signature-too-long-remediation-20260928.md)。

## Done (2026-09-28)

- Production Thinking Signature root-cause follow-up for
  `req_01hJ2YhjMEyjrrVEQFTZpqri`: read-only production evidence showed attempt 1
  returned Kiro 400 `THINKING_SIGNATURE_INVALID`; same-credential retry stripped
  historical reasoning, so attempt 2 no longer hit signature validation and instead
  returned Kiro 400 `CONTENT_LENGTH_EXCEEDS_THRESHOLD`. The direct root cause is that
  outbound Kiro body admission and upstream too-long classification are not centralized:
  the derived retry body was still too large, but production `v0.0.173` handled the
  second error inside the provider branch instead of the common classifier/guard path. Runtime
  config confirmed `payloadGuardMode=on_too_long`, `payloadGuardMaxBytes=460800`;
  the target retry body was about 5.76 MB with 1996 history entries, and 28 same-shape
  rows were exported from the recent 5000 usage window. No production/code mutation
  was performed. See
  [follow-up root-cause report](../../../analysis/production-thinking-signature-followup-root-cause-20260928.md).

- Production Thinking Signature error audit for request
  `req_01tA8uNUqeCYgg94MNMbNaX6`: read-only production evidence showed this ID is
  `data.errorId` on canonical usage row `req_01cs7AQe21bKgNrxrgrygdTN`. Attempt 1
  hit a real Kiro 400 `THINKING_SIGNATURE_INVALID`; the system retried once on the
  same credential with historical reasoning stripped; attempt 2 returned HTTP 200
  headers, produced reasoning output and then failed post-commit with
  `upstream stream read error: error decoding response body`. The audit recommends
  separating prior-attempt failures from final stream failures, adding transport-layer
  stream-read observability and not post-commit replaying or disabling the account
  based on this record. No production or code mutation was performed. See
  [analysis](../../../analysis/production-thinking-signature-error-20260928.md) and
  [topic](topics/production-thinking-signature-error-20260928.md).

- Credential import tags completed: account-owned `tags: Vec<String>` now flows through
  JSON/PgSQL persistence, Admin and main UI import/export/list contracts, single/batch/KAM
  import dialogs, and existing-tag candidate selection. Backend normalization is the final
  boundary; tags do not affect identity, authentication, refresh, dispatch, or upstream
  requests. Rust full regression, focused tag/API tests, both frontend builds, formatting
  and diff checks passed. The old `v0.0.174` was removed and replaced by an annotated
  `v0.0.174` pointing to `83fd06b`; `v0.0.175` was already absent. GitHub Actions
  `Publish Docker Images #231` passed quality, amd64, arm64 and manifest jobs.
  See [credential import tags](topics/credential-import-tags.md).

- 闲置账号后台 Token 主动刷新：
  - 当前请求热路径、Admin 强刷和鉴权失败恢复都不能覆盖长期未调用账号；
  - 已完成 `kiro-account-manager` 对照、可动态配置的服务端 worker、rotation/
    真实 `expires_in` 持久化、失败隔离和有界 shutdown；
  - focused/default/no-default Rust、两套 UI、指定 `19023` 实例闲置账号扫描、
    动态开关、C1 `/cc/v1` 和真实 Claude Code CLI 均已验证；候选 SHA 与限制记录在
    [后台 Token 主动刷新](topics/background-token-refresh.md)；
  - 详情见 [后台 Token 主动刷新](topics/background-token-refresh.md)。

- Service audit and long-request backlog remediation is implementation-complete locally;
  production attribution remains an evidence-only follow-up:
  - obtain redacted dispatch wait/queue/account/lease configuration;
  - obtain receive -> credential-selected -> upstream-send -> headers -> first-chunk ->
    terminal/cancel timestamps;
  - do not change timeout/capacity policy until those facts are available.

- Document disposition cleanup:
  - current valid issues migrated into this plan;
  - first historical archive batch for old slow-first-token/stream-fluidity analysis.
- External pool strategy productization:
  - local capacity queue-first vs external takeover policy;
  - source-verified route concurrency scenarios now distinguish per-API-Key
    admission coupling from independent local/external capacity domains; see
    [route concurrency scenarios](topics/local-external-route-concurrency-scenarios-20260925.md);
  - keep local rescue capacity-aware and prevent direct/external-only requests from returning
  to local credentials;
  - candidate rejection observability and clearer model-stage display;
  - no-local-credential temporary external-direct and quick return to local-first.
  - optional long-window hard-disable policy for fully unavailable external pools, after production recurrence evidence proves it will not disable merely overloaded providers.
- Claude Code/Kiro 协议互转优化计划：
  - 已完成 2026-09-15 `sub2api-kiro` 协议互操作对比和 2026-09-16 优化路线；
  - P0 fixture/contract test 与已知 event shape/tool input/tool-name/SSE lifecycle 的窄范围实现已 `focused-validated`；
  - 2026-09-16/17 已完成隔离真实本地凭据的 normal/alias/usage 闭环和真实 Claude Code CLI
    `2.1.273` 验证；2026-09-18 又在批量刷新全部账号余额后完成当前 HEAD 的
    Sonnet 4.5/Haiku 4.5 成功、thinking 和 tool-use 验证；
  - fake 外部池 non-stream/stream 协议链路已通过；`supportedModels` 的 Claude Code 模型命令
    canonical normalization 已由当前代码和 focused contract 覆盖，但真实第三方池
    discovery/runtime 组合尚未重跑；
  - semantic fallback 仍仅限已知 event key；trim 后 tool pair 的安全配对 invariant 已由
    metadata fixture 和当前 HEAD Rust contract 覆盖，minimal tool-use reconstruction 不实现；
    schema profile、thinking 多块、WebSearch index 和错误分类消费仍不得在真实证据前扩大默认行为；
  - 实现、进度、测试结果和复现记录见 [sub2api-kiro 协议互转优化执行计划](topics/sub2api-kiro-protocol-interop-optimization.md)，
    本批次证据见 [P0 evidence](../../../../feature/evidence/sub2api-kiro-protocol-interop-p0-20260916.md)。
- WebSearch tool-error stability:
  - 当前工作树已把 recoverable MCP/WebSearch execution failures 转换为 Anthropic
    `web_search_tool_result_error`，并保持 `HTTP 200` + `message_stop/end_turn` 的完整
    assistant message 形状；malformed JSON、invalid envelope、missing result、non-UTF8、
    response-too-large、invalid search result 和通用 protocol corruption 仍硬失败。
  - 空 query / 当前 user query 缺失仍在 MCP 前 `400`，因为 C003 真实反事实证明绕过
    本地校验后真实 MCP 会返回 JSON-RPC `-32602` 且没有可用 WebSearch 内容；本项不
    扩大为 query 语义预检，也不新增 MCP 试探请求。
  - Focused unit/handler matrices、full scoped C0、真实 direct native WebSearch、真实
    Claude CLI normal path、fake CLI tool-error/502 对照均已记录。真实 Claude CLI
    `2.1.280` 尚未触发 native WebSearch，因此完整 native CLI C2/C3 仍是后续验证项。
    Summary:
    [WebSearch tool-error stability fix](../../../analysis/websearch-tool-error-stability-fix-20260927.md).
- P001 Kiro weighted payload guard:
  - `sub2api-kiro` 的 Kiro weighted 规则已迁入当前 Rust local Kiro guard：
    ASCII=1、非 ASCII=8，默认 `payloadGuardKiroMaxWeight=1,300,000`；
  - Kiro history trim、current-fit、`stillOversized` 和 payload diagnostics 已切到
    weighted basis；外部 Anthropic/Raw paths 保留 byte basis；
  - Admin API、两套 UI、配置默认值和 report/log 字段已同步；Rust focused `92/0/1`
    和 handler/config/external `16/0/1` 通过，完整 Rust `2187/0/6`、release build、
    fmt/diff、两套 UI build 和 artifact inventory 也通过；
  - 真实 endpoint/model/account fixture、阈值漂移验证和生产 rollout 仍未完成，不能
    把默认 1.3M 视为已被当前生产上游重新确认；
  - 详情见 [P001 weighted 分析](../../../analysis/p001-kiro-payload-guard-weighted-analysis-20260927.md)
    和 [验证计划](../../../analysis/p001-payload-guard-weighted-validation-20260927.md)。
- Scheduler target decision and implementation readiness:
  - core target semantics are accepted in [Decision 001](decisions/001-local-external-scheduler-target-contract.md):
    all upstream errors default to temporary turbulence, priority cannot block healthy-pool
    takeover, cooldown must be strict and auto-recovering, and external direct never falls
    back to local credentials.
  - execute the [current compliance matrix](topics/scheduler-target-compliance-matrix.md)
    through the [sustained scheduling validation](topics/sustained-scheduling-validation.md)
    before changing runtime behavior.
- External-pool HA follow-up after the verified P0:
  - owning issue: [外部池高可用调度与冷却回归](../../../../feature/issues/external-pool-ha-scheduler-cooldown-regression-20260805.md);
  - local root-cause fix and release-candidate validation are complete;
  - remaining work is production rollout/observation plus the larger RoutePlan, candidate
    rejection observability and long-window policy follow-ups. These are not blockers for the
    verified local P0 candidate.
- External-pool stream pre-output retry follow-up:
  - owning issue: [Stream terminal errors and precommit retry](../../../../feature/issues/stream-terminal-errors-and-precommit-retry.md);
  - handoff: [外部池流式首语义输出前错误恢复](topics/external-pool-stream-pre-output-retry-20260806.md);
  - current evidence: `yuenan` / `yuenan-1` stream sampling shows `message_start -> error`
    before content/thinking/tool output, while non-stream succeeds;
  - current code state: focused implementation, 2026-08-07 normal-routing/output rerun, frozen
    Claude CLI and L3-L5 load/chaos gates have passed; final pre-release static/UI/docs/artifact
    gates also passed; `v0.0.134` was published by GitHub Actions `Publish Docker Images #166`;
    remaining work is production rollout observation and renewed `yuenan` / `yuenan-1`
    recurrence checks.
- Claude Code/Kiro 互转运行时验证 follow-up：
  - CLI runner 已补最小脱敏 stdout hash/行数/字节数/可疑行摘要合同；完整长会话动态门
    尚未用当前工作树重跑；
  - external pool `supportedModels` 已增加 Claude Code 模型命令 canonical normalization
    contract，并保留 exact allowlist/unknown-model 本地拒绝作为独立决策；
  - 2026-09-17 已补外部池错误消费边界合同：`model_mapping_miss` 和 `model_unavailable`
    跳过当前池并允许其它合格池，不在同池重放；普通请求 400 仍 fail-closed，协议错误仍
    遵循显式协议重试开关。scoped Cargo 纯策略合同为 `2/2` 通过，HTTP 400 模型不可用
    failover loop 合同为 `1/1` 通过（本地未配置 PG/Redis 时按 helper 安全返回），第三方
    池和本地 provider 完整错误矩阵仍未重跑；
  - 2026-09-17 已补本地 provider 400/404 消费合同：`MODEL_UNAVAILABLE` 的 400/404
    只在有其它可用凭据时跨账号切换，普通 malformed/schema/tool/image/body-invalid
    400 保持单次 fail-closed；scoped fake-upstream 矩阵 `1/1` 通过。该合同不替代真实
    Kiro 404 body 验证，且不改变 thinking signature 的同凭据受控 retry。
  - 当前 HEAD 已补 payload trim/pairing metadata fixture、最终 body 无孤儿断言，以及
    Kiro dispatch 前的 fail-closed tool pairing invariant；local/external public error
    不暴露内部 pool/scheduler 术语。当前树 C0 已通过（主 Rust `2129/0/6 ignored`、
    `kiro_loadtest 31/31`、release build、diff 和 artifact inventory）。
  - 当前 HEAD 动态验证已实际运行：先批量导入 235 条凭据（15 success、220 skipped、
    0 failed），再刷新数据库 237 条余额（233 success、4 failed），筛出 299/302/303
    三个正额度目标账号。冻结 binary SHA-256
    `3133106baa178ea343e3f5542d0b6ffacc26326970f6a19e58d95a5e19558008` 在唯一
    `19023` 实例上完成 health/models、真实 upstream discovery、direct C1 和真实
    Claude CLI `2.1.273` C2；Sonnet thinking、Haiku text、Sonnet Bash
    `tool_use/tool_result`、usage、SSE lifecycle 和无内部术语泄漏均通过，状态为
    `runtime-validated / cli-pass`。服务已停止、`19023` 无残留。

## Next

1. Collect the production-only redacted configuration and request timeline needed to
   attribute the concurrency backlog; no production load or policy change.
2. Perform read-only `v0.0.134` production observation and update the issue/evidence
   indexes without changing usage semantics.
3. Close the Claude Code/Kiro interop follow-ups above before widening fallback behavior.
4. Review and accept the [OpenAI/Kiro protocol interop refactor plan](topics/openai-kiro-protocol-interop-refactor-plan.md);
   no implementation is authorized until the P0 field contract, internal event model,
   upstream protocol matrix, model/catalog policy, reasoning exposure and rollback gates
   are explicitly accepted.
5. Continue the independent documentation archive and scheduler observability follow-ups.
6. Verify registered fallback endpoints with project-root FREE accounts and decide whether
   to implement structured schema-diff capture; keep the request-wide config snapshot
   contract covered by tests. The core implementation is landed and no service binary updater
   is planned.

## Deferred

- Greenfield AI Gateway implementation.
- Full project-wide Markdown migration.
- Deletion of any legacy document.
- Real upstream high-concurrency pressure.
