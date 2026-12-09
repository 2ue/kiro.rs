# Implementation Status

Last reviewed: 2026-11-28 Asia/Shanghai

2026-12-05 released follow-up：[账号目标与有序视觉候选](topics/forced-account-target-policy.md)及[图片整轮切换](topics/forced-account-fallback-vision.md)已发布 `forced-v0.0.302`（`8074c7dc`）。正式完整CI、默认/无默认各3582通过及loadtest31、时序10、双架构manifest和OCI标签核验完成；运行验收八格、真实CLI Read双轮、partial计费、两次真实Free调用通过。见[发布证据](../../../../feature/evidence/account-target-validation-20261205/README.md)和[运行验收](../../../../feature/evidence/account-target-runtime-20261205/README.md)。本项无实现或发布TODO；突发夹具429与未探测Haiku5.5保留为验证边界，未升级生产。

2026-12-03 released follow-up：[forced思考与显示配置](topics/forced-thinking-defaults.md)已发布forced-v0.0.288，默认跟随用户及外显模型默认；两TLS各3447/0/19ignored、负载工具31、时序10、UI112、浏览器7，镜像清单和版本冒烟通过。后续main按模型双三态与统一页另计。

2026-12-03 active follow-up：[同账号模型目录对比诊断](topics/model-access-diagnostics.md)。IDE/CLI 固定身份查询、last good、持久报告和账号诊断 UI 已实现；两分支 Linux 完整门、UI109、浏览器8、双实例HTTP11通过，正在发布。失败复核与清理见[证据](../../../../feature/evidence/model-access-diagnostics-20261203/README.md)。

2026-12-03 released follow-up：请求筛查与思考策略已发布`v0.0.277`、`forced-v0.0.287`。main两TLS各3280项、forced各3444项与负载工具31项、时序10项、UI109、浏览器12和镜像核验通过；额外生命周期63项通过。未部署生产，真实CLI及7项历史源码文本合同未计PASS，见[发布证据](../../../../feature/evidence/request-screening-release-20261203/README.md)。

2026-12-03 implementation-stage follow-up：[可编辑请求筛查规则](topics/request-screening-rules.md)。main、forced-main实施与定向本地验证完成；各21项Rust、109项UI、开发构建和浏览器通过，main额外9,678节选审计通过。16模板默认关闭，可逐条编辑及文本/JSON导入导出。未提交/发布；真实CLI、全量/TLS/release与分布式行为未计通过，见[最终证据](../../../../feature/evidence/request-screening-20261203/README.md)。

2026-12-03 completed follow-up：[思考文本输出与索取拦截](topics/reasoning-output-policy.md)。main、forced-main 本地实现及定向验证完成，两个开关默认关闭；各 27 个 Rust 用例、108 项 UI 测试、开发构建和浏览器通过。未提交/发布；真实 CLI 与全量 release 门仍缺，详见[证据](../../../../feature/evidence/reasoning-policy-20261203/README.md)。

2026-11-23 completed follow-up: [账号模型白名单/黑名单及防风暴](topics/account-model-filter-modes.md)。三个分支已实现并发布；精确源码及全量检查见[发布证据](../../../../feature/evidence/account-model-filter-modes-20261123.md)。本项无剩余实现或发布 TODO。

2026-11-23 completed follow-up: [账号级 rawUsage 统一双字段及发布证据](topics/upstream-raw-usage-accounting.md#最终交付与发布证据2026-11-23).
三模式已完成 main/forced/claude 的完整质量检查及镜像发布；生产 k1–k3 已按后续指令更新到 `0.0.263`，抓包关闭。本项无剩余实现或发布 TODO。

## 本次交接：模型目录与价格来源分离（2026-11-15）

- 实现和验证记录见[模型目录与价格来源专题](topics/model-catalog-and-pricing-sources.md)。Kiro 能力目录、Claude/LiteLLM 价格目录、内置基价和手动覆盖现已分开维护；手动价格覆盖优先，删除后恢复基础价格，缺价只在同 Claude 模型系列内回退。
- 最终本地门禁：价格 `24/24`、手动价格输入 `1/1`、schema guard `2/2`、隔离 PostgreSQL 迁移/持久化/schema `3/3`；默认和无默认特性 Rust 全量测试各 `3206 passed / 18 ignored`，`kiro_loadtest` 各 `31/31`。最后一轮告警修复后，价格、输入校验和 schema guard 定向测试重跑通过。
- 固定 Rust `1.92.0` 的 Clippy 基线、格式检查、locked release build、UI build 和 release inventory 均通过。Claude CLI `2.1.280` 已连接本地候选服务，但请求收到 `401 Invalid API key`，所以没有可报告的真实模型调用结果。
- 本轮启动的 `127.0.0.1:19023` 候选服务已退出；隔离 PostgreSQL 容器已移除。工作树中的 `ui/node_modules` 是既有未跟踪目录，不属于本次提交。

## 当前执行：本地重试健康交接（2026-11-28）

- Current Phase：现网只读取证、本地实现、旧行为复现、HTTP 54/54、CLI 3/3完成；15min持续负载23,664/23,664完成；原实例恢复、假进程清理完成。
- Next Target：本地实现与验证完成，按后续指令发布 main 与 forced-main。
- Active TODO：发布前检查、main → forced-main 合并、两个发布任务与镜像核验。
- 约束：正常首发调度保持；17 机器不写入、不压测；仅 main → forced-main 合并与双分支发布。
- 方案：[本地重试健康交接与共享等待预算](topics/local-retry-health-handoff.md)。

## 当前交接：端点/Region/版本生命周期（2026-11-11）

当前阶段：已实现并完成 FREE 账号真实上游验证，详见 [设计文档 §13](topics/endpoint-rotation-and-client-version-lifecycle.md#13-2026-11-11-真实上游验证矩阵)。

Last Landed：

- MCP 400 根因修复：IdC/Builder ID 的 MCP 请求补 placeholder `x-amzn-kiro-profile-arn`。
- inference、models、MCP 同账号 endpoint 候选；inference、models、MCP、Profile discovery、REST usage 有界 Region 候选。
- 版本生命周期 candidate/active/previous、check/apply/pin/rollback、PostgreSQL CAS、Redis reload。
- 真实上游验证后修复：Portal usage 的 Idp cookie 与 CBOR 数字解码、版本状态 CAS 第二次写入失败、`1.4.x` 模型列表 Profile ARN 与 null 列表、runtime 域名不提供模型列表、无模型请求被模型列表排除导致 WebSearch 不可用。
- `scripts/kiro_capture_schema_diff.py`：两份 capture 的线协议结构差异报告。

Out of scope：官方 Kiro 桌面客户端自身流量的完整 wire capture；自动版本回退、canary、服务二进制自更新。

Current active work: [闲置账号后台 Token 主动刷新](topics/background-token-refresh.md).

Implementation follow-up:
[Thinking Signature 后 Too-Long 修复](topics/thinking-signature-too-long-remediation-20260928.md).

- Scope: fix the confirmed `THINKING_SIGNATURE_INVALID -> CONTENT_LENGTH_EXCEEDS_THRESHOLD`
  gap without making signature retry own payload trimming.
- Landed locally: provider preserves terminal 4xx reason; handler classifies nested too-long
  from attempts/raw fragments; payload guard retry rebuilds from the stripped-reasoning derived
  body. Fake upstream stream/non-stream matrix passed 11 focused tests.
- Next: validate the frozen candidate against the designated `127.0.0.1:19023` instance and
  a low-volume real Kiro upstream request; keep production `152.53.243.159:59137` read-only.

Completed follow-up: [导入账号标签属性](topics/credential-import-tags.md).

Completed read-only follow-up:
[生产 `req_01hJ2YhjMEyjrrVEQFTZpqri` Thinking Signature 根因跟进](topics/production-thinking-signature-error-20260928.md).

- Result: target request is a production `v0.0.173` `/ha/v1/messages` error where
  attempt 1 returned Kiro HTTP 400 `THINKING_SIGNATURE_INVALID`, then the same-credential
  signature retry stripped historical reasoning and attempt 2 returned Kiro HTTP 400
  `CONTENT_LENGTH_EXCEEDS_THRESHOLD`. The second attempt does not repeat signature because
  the retry body no longer contains the historical signed thinking; it exposes the next
  validation failure.
- Key classification: the direct root cause is that outbound Kiro body admission and
  upstream too-long classification are not centralized. The derived retry body still
  exceeded Kiro limits, but its `CONTENT_LENGTH_EXCEEDS_THRESHOLD` was wrapped inside
  the provider branch instead of going through the common classifier/guard path.
- Current-window cohort: 28 matching rows in the recent 5000 usage records share
  `/ha/v1/messages`, `claude-opus-4-8`, credential `#1428`, about `5.76 MB`,
  `1996` history entries and the same `THINKING_SIGNATURE_INVALID ->
  CONTENT_LENGTH_EXCEEDS_THRESHOLD` chain.
- Safety boundary honored: no production mutation, restart, migration, Redis write,
  credential change, code edit, release, or production load test was performed.
- Output:
  [follow-up root-cause report](../../../analysis/production-thinking-signature-followup-root-cause-20260928.md)
  and local evidence under
  `tmp/prod-evidence/20260928-162208-152.53.243.159-signature-followup/`.

[生产 Thinking Signature 错误审计 2026-09-28](topics/production-thinking-signature-error-20260928.md).

- Result: user-visible error ID `req_01tA8uNUqeCYgg94MNMbNaX6` maps to
  `usage_records.data.errorId` on canonical usage row `req_01cs7AQe21bKgNrxrgrygdTN`.
  Attempt 1 was a real Kiro HTTP 400 `THINKING_SIGNATURE_INVALID`; the service then retried
  once on the same credential with historical reasoning stripped. Attempt 2 received HTTP 200
  headers, emitted 167 reasoning frames before first output, committed downstream, and then
  failed while reading the stream body with `error decoding response body`.
- Key classification: `THINKING_SIGNATURE_INVALID` is a prior-attempt failure, while the final
  request failure is the second attempt's post-commit stream read error. The evidence does not
  prove that all stream read errors are caused by signature invalidation.
- Safety boundary honored: no production mutation, restart, migration, Redis write, credential
  change, code edit, release, or production load test was performed.
- Output: [production Thinking Signature analysis](../../../analysis/production-thinking-signature-error-20260928.md)
  and local evidence under
  `tmp/prod-evidence/20260928-145914-152.53.243.159-thinking-signature/`.

- Plan phase: implementation, local regression and the user-authorized replacement
  `v0.0.174` release complete.
- Last verified: Rust full regression `2196 passed / 0 failed / 6 ignored` plus
  `kiro_loadtest 31/31`; main UI typecheck/build, Admin UI build, formatting and diff
  checks passed. The tag topic records the focused model/API/import tests.
- Release evidence: feature commit `05bbbf3`, release commit `83fd06b`, old `v0.0.174`
  removed and recreated, `v0.0.175` already absent, and remote `main`/`v0.0.174` now
  point to `83fd06b`. GitHub Actions `Publish Docker Images #231` (`36378663559`)
  passed quality, amd64, arm64 and manifest jobs.

- Plan phase: implementation and local release verification complete; release tag and
  remote workflow status remain to be recorded after the release push.
- Last verified fact: the designated local instance ran the new candidate and emitted
  `scanned=3 attempted=3 refreshed=3 skipped=0 failed=0`; dynamic Admin disable/restore
  and C1/C2 protocol checks also passed.
- Remaining TODO: publish the next patch tag, verify the tag workflow quality/image/
  manifest jobs, and keep production observation separate from local verification.

- Plan phase: implementation and local verification complete; `v0.0.172` source/tag are pushed, and Docker image workflow #228 is pending completion.
- Compatibility invariant: existing `apiKey`/`apiKeys` remain accepted; an unmanaged key
  continues to inherit global `requestAdmission`.
- Current scope: independent per-key HTTP admission settings and key-list UI; local and
  external scheduler capacity remains shared and is not claimed as isolated here.
- Done this phase: compatibility merge, Admin API/key list, per-key RPM/concurrency/queue,
  atomic live policy snapshots, two-key HTTP mock pressure tests, two-instance scope test,
  and both UI surfaces.
- Last verified: default Rust `2179 passed / 6 ignored` plus loadtest `31/31`; no-default
  full suite passed; Clippy `764 <= 849`; all-target check and release build passed;
  both frontend builds, fake-upstream smoke `12/12`, and artifact inventory passed.
  Exact `0.0.172` release binaries were rebuilt; `kiro-rs --version` reported
  `0.0.172`, and the post-build artifact inventory passed. A follow-up local mock
  rerun passed admission `27/27`, authentication `4/4`, Admin/key compatibility
  filters, and the runner safety contract `5/5`; no account-backed instance was hit.
- The final rerun's artifact inventory passed with
  `targets=0 reservations=0 target_processes=0 blockers=0`. Changed-document
  links and diff hygiene passed. The repository-wide feature-doc checker remains
  blocked by 20 findings in unchanged historical issue reports; the Docker
  workflow state remains pending because the unauthenticated status query returned
  HTTP 403.
- Next: confirm Docker workflow #228 and the published multi-architecture manifest,
  then close release evidence; preserve the documented per-instance limit and
  shared local/external scheduler boundary.

Related active follow-up: [Service audit and backlog causality](topics/service-audit-and-backlog-causality.md).

- Plan phase: service-audit/backlog implementation complete; local validation complete;
  production attribution evidence pending.
- Hard constraints: preserve current request/queue/stream/RPM limits; no production load; do not mutate the user-provided untracked analysis/refactor documents or `.kilo` state.
- Next: collect only the missing redacted production configuration and request timeline;
  do not change policy based on local fake-upstream evidence alone.

Related active follow-up: WebSearch tool-error stability.

- Plan phase: local implementation and validation complete; production rollout not started.
- User-facing design: keep light current-user-query validation for deterministic empty-query
  failures, but return recoverable MCP/WebSearch execution failures as Anthropic
  `web_search_tool_result_error` inside `HTTP 200` assistant messages so Claude Code CLI does
  not treat them as API-layer failures.
- Boundary: malformed/unsafe MCP protocol responses, oversized/non-UTF8 bodies, missing result
  and invalid search-result payloads still fail hard; the patch does not implement a second
  model inference loop or change external-pool retry/deadline policy.
- Last verified: focused WebSearch unit and handler matrices passed; full scoped C0 passed
  `2183/0/6 ignored` plus `kiro_loadtest 31/31`, release build, fmt and diff. Frozen binary
  SHA-256 `84f1acae7ffc8c6f9d630ff2d681d443d160857c96a097df3e05348b7e673bb7` is running on
  the designated `127.0.0.1:19023` instance for local validation. Real direct native
  WebSearch succeeded for stream/non-stream and rejected empty/stale-query cases before MCP;
  real Claude Code CLI `2.1.280` did not emit native WebSearch, while a protocol-shape fake
  server proved `HTTP 200 + tool_result_error` completes and `HTTP 502` enters repeated CLI
  retry/error behavior. Summary:
  [WebSearch tool-error stability fix](../../../analysis/websearch-tool-error-stability-fix-20260927.md).

Related active follow-up: P001 Kiro weighted payload guard.

- Plan phase: Kiro-specific weighted guard migration is implemented and locally focused-validated;
  production rollout and current endpoint/model/account threshold confirmation remain open.
- User-facing design: local Kiro payload size uses serialized-payload weighted units
  (`ASCII=1`, non-ASCII `=8`) with default `payloadGuardKiroMaxWeight=1,300,000`;
  external Anthropic/Raw paths retain byte-based guard semantics.
- Last verified: Rust payload guard `92 passed / 0 failed / 1 ignored`; handler/config/external
  payload subset `16 passed / 0 failed / 1 ignored`; complete scoped Rust suite
  `2187 passed / 0 failed / 6 ignored`; Rust release build, `cargo fmt --check`,
  `git diff --check`, UI typecheck/build, Admin UI build, and artifact inventory all passed.
  Report/log fields now include `limitBasis`, `originalWeight`, `finalWeight`, and `maxWeight`.
- Remaining evidence: low-risk real upstream fixtures for the current endpoint/model/account;
  no production load or remote mutation was performed. Summary:
  [P001 Kiro weighted payload guard analysis](../../../analysis/p001-kiro-payload-guard-weighted-analysis-20260927.md).

Current phase:

- Current Rust runtime/scheduler stabilization plan created.
- External pool hot-path fix is implemented and locally validated.
- Wave 1 local-account WebSearch direct/CLI focused fix is implemented and live-verified on `127.0.0.1:9022`.
- Documentation migration/archival is in progress.
- Issue-status governance added: `feature/issues` now has a current blocker/status rollup, and this plan records when issue docs, the rollup index, and plan-tree state must be updated together.
- Downstream usage standard-field guard residual code fixes are implemented and focused-tested; final candidate, isolated usage-shape smoke, UI/API rollup distinction, and production recurrence remain pending.
- Account-card subscription classification now distinguishes `Pro Max` from generic `Pro`; focused Rust/UI/admin-ui validation passed, while final candidate/browser validation remains open.
- Current scoped patch release gate passed on 2026-08-01 and was published as `v0.0.130`. Broader production recurrence, image-source matrix, browser, load/chaos, and architecture gates remain post-release work rather than closed issues.
- 2026-08-02 route-policy config-authority focused pass is implemented and tagged as `v0.0.131`: built-in routes remain fixed entrypoints, but cache, usage, prompt injection, external-pool route rules, and cache namespace are selected by configuration, not by hardcoded `/cc`/`/v1`/`/ha`/`/na` path checks. The handler configuration matrix and frozen-candidate Claude Code CLI fake-upstream suite passed. The first remote Docker publish run `30757990049` failed in the Clippy baseline before image build; the bucket regression was fixed without loosening the baseline, the failed tag was explicitly recreated, and Docker publish run `30800052601` (`#162`) completed successfully. Live service reload, browser interaction, real CLI dynamic configuration, and production recurrence remain open as post-release observation.
- 2026-08-02 user ordering clarification recorded: the language-constraint first-language-lock issue and the usage-cleanup UI/semantics consistency issue were raised before the later `152.53.243.159` / `152.53.194.170` production audit, so they must be completed first. The production audit remains registered as the third task. All three remain open and are not treated as fixed by `v0.0.131`.
- 2026-08-02 language-constraint validation expanded: source inspection found no server-side first-language state; direct HTTP, real Claude Code CLI short/reverse/long-history sessions, simulated compacted-summary switches and opposite-language concurrent sessions followed the latest user language. Actual Claude Code automatic compact threshold and user-failure-transcript evidence remain open; no forced language override was implemented.
- 2026-08-02 usage cleanup UX/cache validation expanded: both UIs now share the 7-day default, queued status label, optional preview semantics and stale-preview invalidation; usage summary/dashboard Admin cache writes are synchronous to prevent cleanup-time stale-cache resurrection. UI checks/builds, focused cleanup tests, isolated PostgreSQL/Redis cleanup `41/41 x 3`, and real browser interaction passed; dynamic multi-instance cache race and production-scale performance remain open.
- 2026-08-03 usage cleanup batch limit follow-up implemented and focused-verified: `每批数量` default remains 250, backend/UI max is now 5,000, old PostgreSQL CHECK constraints migrate via `usage-cleanup-batch-size-limit-v1`, migration-disabled old schemas fail compatibility early, and both UIs disclose the same bound. Validation passed: `usage_cleanup_request 4/4`, migration test `1/1`, schema guard test `1/1`, cleanup group `42/42`, UI check/build, admin-ui build, cargo fmt/check, and Clippy baseline. Production-scale throughput and dynamic multi-instance/Redis chaos remain open.
- 2026-08-03 `v0.0.131` release recovery completed: repaired commit `511cebb` was pushed to `main`, the failed `v0.0.131` tag was deleted/recreated on that commit, and `Publish Docker Images #162` completed successfully in `25m 36s` with quality, amd64/arm64 image builds, and manifest creation all green.
- 2026-08-03 `159/170` usage-error audit completed as read-only evidence pass: both hosts run `v0.0.123`; P001 external prompt-too-long preflight and P002 usage-standard large fields map to known later fixes, P003 external retryable 5xx already exhausts both enabled pools before client 502, and P004 external 400 is a diagnostic gap rather than a retry candidate. Evidence is under `tmp/prod-evidence/20260803-025431-usage-audit-159-170/`; production recurrence after upgrade and Admin-only upstream diagnostic enhancement remain open.
- 2026-08-04 external-pool priority/direct/model/retry audit updated across 159/170/142 evidence: existing records do not prove external direct silently rescues to local credentials; the local-error samples are only-local entries such as `/dfcache/onlylocal`. `usage` 明细只保存请求决策轨迹，不保存完整运行时配置快照。Body/model P0 fixes and retry mechanics remain useful: selection is based on route/config/capacity/cooldown/model support, `请求正文模式` is only selected-pool body processing, Raw routes can retry into a normalized pool when the body parses as `MessagesRequest`, runtime external-pool requests default `anthropic-version: 2023-06-01` when the client omits it, and “外部池最多尝试” / “同池重试次数” / 跨池状态码 / 网络 / 协议 / 同池重试配置 are separated. The old 2026-08-04 conclusion that ordinary consecutive transient failures should escalate pool cooldown up to 300s is superseded by the 2026-08-05 HA target and must not be used for release. Evidence: [External pool body-mode/model routing fix 2026-08-04](../../../../feature/evidence/external-pool-body-mode-model-routing-fix-20260804.md) and superseded [External pool retry/cooldown focused validation 2026-08-04](../../../../feature/evidence/external-pool-retry-cooldown-fix-20260804.md).
- 2026-08-04 external-pool usage billing/raw-cost verification passed: stream OpenAI-compatible usage capture, raw-vs-shaped usage separation, PgSQL usage/pricing persistence, PgSQL external billing rollup, Redis Dashboard materialization, Admin UI build, docs contract, diff check and fmt all passed locally. Evidence: [External pool billing verification 2026-08-04](../../../../feature/evidence/external-pool-billing-verification-20260804.md). Production observation after rollout remains open.
- 2026-08-04 local-rescue boundary refinement is implemented and focused-verified: after a
  local-first request falls back to an external pool, external failure may return to local
  only when the fresh local route state is `Ready` with dispatchable capacity remaining.
  External direct, no-local-credential, all-disabled, unsupported-model, Redis-degraded and
  risk-circuit states remain external-only. Capacity-recovery and exhausted-capacity matrices
  passed through scoped Cargo; production recurrence remains a separate observation gate.
- 2026-08-04 scheduler architecture analysis is source-verified and design-complete for
  the current planning phase. The issue document records the real request-admission,
  local-account, external-pool, retry, cooldown, queue, fallback/rescue and WebSearch/MCP
  paths; a target RoutePlan/finite-state-machine, shared deadline/attempt semantics,
  health-aware priority overflow, configuration regrouping, `sub2api` comparison and
  validation matrix are included. On 2026-08-05 the user confirmed the core target:
  all upstream errors default to temporary turbulence, priority cannot block healthy-pool
  takeover, cooldown must be strict and auto-recovering, and external direct never falls
  back to local credentials. Implementation is now ready under the focused execution plan.
- 2026-08-04/05 target scheduler contract and compliance records:
  - [Decision 001](decisions/001-local-external-scheduler-target-contract.md) is
    `Accepted / user-core-target-confirmed / implementation-ready`; external direct
    boundaries, local-first fallback, bounded local rescue, retry/cooldown, configuration
    authority, shared deadline and observability requirements are separated from tunable
    implementation parameters.
  - [Unified target state machine and test contract](topics/scheduler-target-state-machine-and-test-contract.md)
    records the full route-mode matrix, error-action matrix, health-aware priority requirement,
    page-field semantics, staged implementation plan and real sustained HTTP validation gates.
  - [Scheduler target compliance matrix](topics/scheduler-target-compliance-matrix.md)
    records current status as focused/local partial/non-conformant/not-yet-tested. It
    explicitly identifies hard priority ordering, non-unified wait budgets and missing
    candidate/attempt observability as remaining structural gaps.
  - [Sustained scheduling validation](topics/sustained-scheduling-validation.md) defines the
    required isolated L0-L5 fake-upstream, multi-account/multi-pool, fault-wave, two-instance,
    Redis/PgSQL and 15–30 minute soak gates. No complete run has been claimed yet.
- 2026-08-05 external-pool HA scheduler execution plan added:
  [外部池高可用调度执行计划](topics/external-pool-ha-scheduler-execution-plan-20260805.md)
  defines the current P0 work: ordinary upstream errors are request-level exclusion and soft
  health signals first, not default long pool cooldown; validation must cover sustained
  errors, random errors, high concurrency, client retry amplification, recovery, route
  boundaries, usage independence and resource cleanup.
- Focused confirmation evidence is recorded in
  [scheduler target contract focused validation 2026-08-04](../../../../feature/evidence/scheduler-target-contract-focused-validation-20260804.md):
  external pool `10/10`, handler fallback/rescue `9/9`, Node contracts `104 total / 92 passed /
  12 skipped`, docs/diff pass. The evidence explicitly keeps health-aware priority overflow,
  shared end-to-end deadline, candidate/attempt observability, multi-instance races and L1–L5
  sustained scheduling open.
- 2026-08-05 Redis scheduler/usage joint-fault boundary was rechecked. The previously observed
  `latency-75-round-1` failure was not deterministic: after adding elapsed/breaker/route-state
  diagnostics to the assertion, a complete one-round matrix passed, then a three-round matrix
  passed `24/24` exact invocations. Measured 75ms scenarios stayed at `77–101ms`, while 500ms
  scenarios failed closed and recovered as designed. No production deadline or breaker threshold
  was relaxed. Evidence: [scheduler shared deadline and Redis chaos 2026-08-05](../../../../feature/evidence/scheduler-shared-deadline-and-load-chaos-20260805.md).
- 2026-08-05 final frozen candidate dynamic load gate completed with fresh caller-owned
  PostgreSQL databases and isolated Redis DBs. L3 passed `9/9`, L4 passed `12/12`, external
  priority failover passed with high-priority failure takeover/recovery and no direct-to-local
  rescue, and L5 passed `3/3` (`180s` long-stream, `1380/1380` success, `60s` idle recovery,
  RSS/FD settled). The L5 runner now warms the service with 12 successful requests before
  taking the resource baseline so allocator/connection-pool warm-up is not reported as a leak.
  Evidence is appended to [scheduler shared deadline and Redis chaos 2026-08-05](../../../../feature/evidence/scheduler-shared-deadline-and-load-chaos-20260805.md).
- 2026-08-05 external-pool HA P0 root cause fixed and release-candidate verified:
  the current process was consuming its own Redis external-pool mutation event and clearing
  the freshly merged authoritative snapshot. A per-process `origin` marker now prevents
  self-invalidation while preserving peer invalidation and legacy events without an origin.
  Three rounds of real HTTP multi-pool failover/recovery, 256-concurrency plus 1800 RPM/60s
  sustained traffic, external-direct route boundary, isolated PgSQL/Redis regression,
  full Rust (`1896/0/6 ignored` plus `kiro_loadtest 31/31`), format/diff and artifact gates
  passed. The candidate was released as `v0.0.133`; GitHub Actions `Publish Docker Images #164`
  completed successfully for quality, amd64/arm64 builds and manifest. Evidence:
  [external-pool HA scheduler validation 2026-08-05](../../../../feature/evidence/external-pool-ha-scheduler-validation-20260805.md).
- 2026-08-06 external-pool stream pre-output retry focused implementation validated:
  production/user sample
  `req_01KaWrDY5oZkY13XQqdJB9PH` shows `外部直连` stream `HTTP 200` followed by
  `external upstream emitted an error event` from `#18 yuenan-1`. Sampling against `yuenan`
  and `yuenan-1` found a recoverable-looking `message_start -> error` pattern before any
  content/thinking/tool output, while non-stream calls in the same sample succeeded. The root
  cause was code shape: external stream `HTTP 2xx` returned `Response` before reading the SSE
  body, so body-phase errors could not re-enter the cross-pool retry loop. The working tree now
  implements protocol-only SSE buffering before downstream commit, retryable external-pool
  failover on pre-output error/read/idle/EOF, global default plus per-pool override, storage/admin/UI
  wiring, and focused fake-upstream validation. User-requested normal-output and scheduling
  regression also passed for external stream/non-stream, local stream/non-stream, external direct
  stream/non-stream, local-first fallback/rescue classifier boundaries and route config authority.
  Real Claude Code CLI, load/chaos, production rollout observation and `yuenan` / `yuenan-1`
  recurrence checks remain open. Handoff:
  [external-pool stream pre-output retry](topics/external-pool-stream-pre-output-retry-20260806.md).
- 2026-08-07 user-requested normal scheduling/output rerun passed for the same stream
  pre-output retry working tree. `cargo +1.92.0` scoped batches covered external stream
  recovery/storage, external normal non-stream/stream usage, external direct stream/non-stream
  with zero local hits, local stream/non-stream success, local-first fallback/rescue classifier
  boundaries, fresh local Ready, Redis degraded and route config authority. Rust fmt/check,
  diff hygiene, feature-doc links, artifact inventory and UI/admin-ui builds also passed. This is
  still focused local evidence; real Claude Code CLI, load/chaos and production observation remained open at that checkpoint.
- 2026-08-07 final frozen candidate gate for the stream pre-output retry working tree passed:
  `kiro-rs` SHA-256 `eec71c67ce49ee9003d2cd70fae0d8ebfef1d44f72ee56bda8bb7c7ee592b688` and
  `kiro_loadtest` SHA-256 `023f3e961cdbc56e32f46f896ac66494b1a92d0e182728ddaddbeb5b8ed90e4d`.
  The scoped C0 batch passed Rust fmt, full `cargo +1.92.0 test --locked`, all-target check,
  and release build for `kiro-rs` / `kiro_loadtest`. Real Claude Code CLI `2.1.221`
  fake-upstream gates passed as bare `20/20`, long-session `5 sessions / 110 turns /
  100 tool pairs / leakMatches=0`, and thinking-wire rerun `60/60`. Frozen load/chaos passed
  L3 `9/9`, L4 `12/12`, and L5 `900s` soak with `6820/6820` long-stream successes plus
  `300s` idle RSS/FD recovery and post-soak normal recovery. Production rollout observation and
  renewed `yuenan` / `yuenan-1` recurrence checks remain post-release work.
- 2026-08-07 first remote `v0.0.134` tag publish attempt failed in GitHub Actions
  `Publish Docker Images #165` at the `quality / Frontend and Rust quality gate` before image
  publication. Local release-quality reproduction found only Clippy baseline bucket regressions
  in the new stream pre-output retry code (`derivable_impls` for the retry-mode default and
  `single_match` in the SSE commit classifier). The fix derives `Default` and rewrites the
  single-pattern match without changing runtime behavior; local release-quality Clippy baseline
  now passes with `813 <= 849`. Final local static/UI/document/artifact gates also passed after
  this lint fix. The failed tag must be deleted/recreated before republishing so GitHub treats
  the replacement tag as a new tag-created event.
- 2026-08-07 `v0.0.134` release recovery completed: repaired commit `87f79b7` was pushed to
  `main`, the failed remote `v0.0.134` tag was deleted/recreated so `v0.0.134^{}` peels to
  `87f79b7a32b2668f2213d7a4f0702abf5680473b`, and GitHub Actions `Publish Docker Images #166`
  (`31145966147`) completed successfully for the quality gate, image build matrix and manifest.
  Production rollout observation and renewed `yuenan` / `yuenan-1` recurrence checks remain
  post-release work.
- 2026-09-15 external-pool quality-aware scheduling implementation completed on the current
  feature branch: Redis-backed passive EWMA sampling, hard priority tiers, Top-K weighted
  selection, probation/probe/recovery, configuration validation, status/UI contracts and L2
  high-concurrency fake-upstream coverage are present. This pass additionally made
  `externalPoolDegradeWindowSecs` operational, counted post-header stream SSE/read failures as
  quality failures, preserved longer probation TTLs during sampling, reset the backoff level after
  a completed recovery ramp, and made manual pool cooldown clearing remove passive quality state.
  Focused quality tests passed (`47/47`), recovery-level regression passed (`2/2`), the new
  degradation-window regression and Redis probation-level reset regressions passed, Rust
  `cargo check --all-targets --locked` and format checks passed, `external_pool::tests`
  passed (`343/343`), and the quality-branch baseline complete Rust binary regression covered
  2,055 non-ignored tests (the first full run had one flaky body-boundary failure; that case
  passed in an isolated rerun). A subsequent full run on the current shared worktree, which
  also contains concurrent region-rotation changes, passed `2074/0/6 ignored` in the main
  binary plus `kiro_loadtest 31/31` (`2105` non-ignored tests total). UI typecheck/build passed,
  and `admin-ui` build passed after restoring the lockfile-declared local dependency; sub2api
  settings/`ReportResult` remain separate follow-up work.
- 2026-09-16/17 Claude Code ↔ Kiro 协议互转 P0 focused and isolated-real validation
  was completed on `v0.0.163` (`5313bc1`): known Kiro event keys accept nested/top-level payloads,
  complete JSON tool inputs remain ordered tool fragments, serialized Kiro payloads keep
  mapped tool names consistent across definitions/history/tool-choice steering, and nested
  thinking/text/tool events preserve Anthropic SSE lifecycle and usage fields. Full Rust
  tests passed (`2113/0/6 ignored` plus `kiro_loadtest 31/31`), parser/decoder/events/stream/
  converter focused contracts passed, and all scoped targets were removed. A low-concurrency
  isolated temporary service loaded `235` user-provided Kiro accounts without modifying the
  source file; direct malformed requests returned `400`, quota-exhausted real-account calls
  were normalized to `502`, real Claude Code CLI `2.1.273` `sonnet` alias completed with
  `local_credential/local_success` and non-zero usage, and fake external-pool non-stream/stream
  SSE cases returned `200`. Thinking/tool-use real-account cases remain partial because the
  selected accounts returned Kiro `402 quota exhausted`. The temporary pool
  `supportedModels` whitelist mismatch observed in that historical run is covered by the later
  Claude Code model-name canonicalization contract; real third-party pool discovery/runtime
  remains unverified.
  Evidence and cleanup details are in
  [P0 interop evidence](../../../../feature/evidence/sub2api-kiro-protocol-interop-p0-20260916.md).
- 2026-09-18 current-HEAD interop follow-up on `09c0021` / `v0.0.164`:
  added `feature/tests/fixtures/payload-guard-trim-pairing.json` and a Rust contract that
  executes complete logical-turn trimming, preserves the active current tool pair, deletes an
  orphan result without reconstructing an unknown tool use, and asserts the final serialized
  Kiro body has identical tool-use/tool-result ID sets. The production Kiro guard now performs
  a final fail-closed `tool_use`/`tool_result` invariant check before dispatch; local and
  external public errors do not expose internal pool/scheduler wording. Payload guard suite
  passed `73/0/1 ignored`, the new invariant contract passed `1/0/0`, the fixture contract
  passed `1/0/0`, and current-tree C0 passed `2129/0/6 ignored` plus `kiro_loadtest 31/31`,
  release build, diff and artifact inventory. Scoped targets and reservations were removed.
  External-pool model canonicalization, model-mapping/model-unavailable cross-pool boundaries,
  and local provider 400/404 consumption are already present in current code and have focused
  contracts; real third-party discovery/runtime remains unverified.
- 2026-09-18 external-pool quality scheduling zero-dispatch remediation:
  - Confirmed the upgrade-compatibility defect: the quality-aware scheduling default was
    accidentally enabled. Rust/UI/Admin UI defaults now all resolve to `false`; explicit `true`
    remains supported.
  - Ordinary transient `429/5xx/network/protocol` failures no longer escalate through
    `externalPoolTransientFailureCooldownThreshold` into pool hard cooldown. The field remains
    only for API/config compatibility; transient streak remains a short-lived ranking signal.
  - Quality samples and probation writes now use an isolated Redis connection manager and a
    bounded 32-task semaphore. Saturated sample work is dropped rather than delaying coordinator,
    lease acquisition or dispatch fencing.
  - Relative probation is evaluated from the current request's full eligible cohort after
    path/model/cooldown/concurrency/runtime admission. A no-sample cold start falls back exactly
    to the legacy selector; selector invariant failure now returns bounded 503 instead of spinning.
  - Focused quality selector validation passed `15/15`; current-production coordinator/Redis
    contention remains unconfirmed and requires read-only production evidence.

Last landed evidence:

- 2026-08-06/07 external-pool stream pre-output retry focused validation:
  [External-pool stream pre-output retry validation](../../../../feature/evidence/external-pool-stream-pre-output-retry-validation-20260806.md).
  `external_pool_stream_` real local PgSQL/Redis `6/6`; storage persistence `1/1`;
  pre-output effective mode/classifier `2/2`; normal external stream/non-stream usage/body
  targeted tests `8` commands passed; routing/config classifier batch passed across external
  fallback, direct external, local preflight, fresh local Ready, Redis degraded, local rescue,
  normalized external stream/non-stream fallback and route config authority; `cargo check
  --all-targets --locked`, `cargo fmt --all -- --check`, `git diff --check`, UI/admin-ui
  gates and build artifact inventory passed. 2026-08-07 rerun used `cargo +1.92.0` and added
  exact external normal-output/usage checks plus UI/admin-ui build reruns. Final frozen candidate
  CLI/load gates also passed: Claude CLI bare `20/20`, long-session `110 turns`, thinking-wire
  rerun `60/60`, load L3 `9/9`, L4 `12/12`, L5 `900s` soak `6820/6820` with RSS/FD recovery.
  The release-quality Clippy recovery rerun passed after the behavior-neutral lint fix:
  `813 <= 849`; the post-fix Rust fmt/check, diff hygiene, feature docs, UI/admin-ui builds and
  build artifact inventory also passed.
  The repaired tag was published as `v0.0.134` by GitHub Actions `Publish Docker Images #166`.
  Production rollout observation remains pending.
- 2026-09-16/17 Claude Code/Kiro isolated runtime validation:
  [P0 interop evidence](../../../../feature/evidence/sub2api-kiro-protocol-interop-p0-20260916.md).
  Frozen binary SHA-256 `e00a99d2c8528c66d45485ba5c979e2d820f04688793fdf9a0ccdfa9a219ec4e`;
  account file SHA-256 `4f8c943b8a669b1a81ae23d3c7d8fc688db5cd0bab69973d367b88f3334cd9b6`;
  Claude CLI `2.1.273`; direct C1 alias/normal cases, C2 CLI normal/usage, fake external
  stream lifecycle and cleanup passed. Real thinking/tool-use are explicitly partial because
  the available credentials returned `402 quota exhausted`; the original runner
  `publicLeak=true` warning is now covered by a static leak-scanner contract and future reports
  retain only stdout hashes, counts and redacted suspicious-line summaries. Admin deletion of
  the temporary external pool returned `200`; temporary PgSQL/Redis/ports/target/processes
  were cleaned. The external-pool `supportedModels` mismatch observed in that run is covered by
  the later Claude Code model-name canonicalization contract; real third-party pool discovery
  is still not rerun, and this historical report is not current-HEAD runtime PASS evidence.
- 2026-09-17 protocol retry-boundary follow-up:
  - External-pool `model_mapping_miss` and `model_unavailable` are now treated as
    pool/model route errors: the current pool is excluded for this request and another
    eligible pool may be attempted, including when upstream reports model unavailability
    as HTTP 400. They never replay on the same pool.
  - Ordinary malformed/schema/tool/image/payload 400 remains fail-closed. Protocol
    response errors remain controlled by `external_pool_retry_on_protocol_error`, and
    network errors remain controlled by `external_pool_retry_on_network_error`.
  - Focused scoped Cargo `external_pool_retry_boundary`: `2 passed / 0 failed / 0 ignored`;
    the fake-chain HTTP 400 model-unavailable failover contract also passed
    `1 passed / 0 failed / 0 ignored` at compile/test level; the test safely returned early
    because this workspace has no `KIRO_RS_TEST_POSTGRES_URL` / `KIRO_RS_TEST_REDIS_URL`.
    `cargo fmt --check` and `git diff --check` passed. The wrapper removed the isolated
    target after the run; no service, port, database or Redis resource was created.
  - This is a contract-level protocol interop fix, not a billing/usage-policy change.
- 2026-09-17 local provider 400/404 consumption contract:
  - The fake provider HTTP matrix now includes `model_unavailable_404`. Both
    `MODEL_UNAVAILABLE` 400 and 404 responses switch credentials only when another
    usable local credential exists and the request budget allows it; the same
    credential is never replayed.
  - Ordinary malformed/schema/tool/image/body-invalid 400 remains one-send
    fail-closed. The contract does not expand into external-pool failover and does
    not reinterpret `402 quota exhausted` as a protocol error.
  - Scoped Cargo `proto-interop-provider-retry-boundary-404` passed
    `1 passed / 0 failed / 0 ignored`; `git diff --check` passed and the wrapper
    removed the isolated target and reservation. This is a fake-upstream source
    contract, not proof of a real Kiro 404 body shape.
- 2026-09-18 current-HEAD runtime verification was actually executed with the frozen
  release binary (`3133106baa178ea343e3f5542d0b6ffacc26326970f6a19e58d95a5e19558008`)
  on the single designated `127.0.0.1:19023` instance. The system batch-imported
  `235` credentials (`15 success / 220 skipped / 0 failed`) and refreshed balances for
  all `237` database credentials (`233 success / 4 failed`). Fresh positive-balance
  candidates `299/302/303` each returned nine real upstream models including
  `claude-sonnet-4.5` and `claude-haiku-4.5`. Direct C1 requests for both models
  returned `200`; real Claude CLI `2.1.273` completed Sonnet thinking, Haiku text,
  and a Sonnet Bash `tool_use/tool_result` case with non-zero usage and complete
  stream lifecycle. No internal pool/scheduler/credential terms leaked. The service
  was stopped and port `19023` was confirmed clear. Current-HEAD dynamic status is
  `runtime-validated / cli-pass`; real third-party pool discovery/runtime remains open.
- `external_pool_cached_immediate_availability` real local PgSQL/Redis: `2 passed / 0 failed`.
- `external_pool_immediate_availability_requires_current_capacity_and_recovers`: `1 passed / 0 failed`.
- `external_fallback`: `9 passed / 0 failed`.
- `raw_external`: `2 passed / 0 failed`.
- `preflight_external_error`: `1 passed / 0 failed`.
- `cargo fmt --check`: pass.
- `cargo check --all-targets --locked`: pass.
- clippy baseline: `813 <= 849`.
- build artifact inventory: `targets=0 reservations=0 target_processes=0 blockers=0`.
- 2026-07-31 documentation governance:
  - [Current issue status index](../../../../feature/issues/current-issue-status-index-20260731.md) created.
  - [Issue analysis priority queue](../../../../feature/issues/issue-analysis-priority-queue-20260731.md) created.
  - [Issue status governance](indexes/issue-status-governance.md) created.
  - [Single issue index](../../../../feature/issues/README.md) links to the rollup.
- 2026-07-31 Wave 1 local-account focused fixes:
  - Native WebSearch now supports the official version-family shape `web_search_YYYYMMDD`; known current versions are tracked for observability and future-looking versions are allowed through the same basic server-side WebSearch path.
  - Mixed native WebSearch now executes the server-side MCP/WebSearch branch instead of falling through to ordinary `tool_use name="web_search"`.
  - Claude Code-style `<search_web><query>...</query></search_web>` pseudo XML recovery is covered by focused stream/non-stream tests.
  - Real direct local-account validation on `127.0.0.1:9022` passed for `web_search_20250305`, `web_search_20260318`, future-looking `web_search_20270101`, and mixed native + `echo_value`: all HTTP 200 with `server_tool_use=1` and `web_search_tool_result=1`; request ids `req_01GDJcJ8QCyBm5q4j6MZzzhW`, `req_01FuBYdXdnQBk8f3rmGgMnE1`, `req_01Z1k1iXfg8qLFX38PerhnXd`, `req_01DoTcTMR8zc37cqd584eopP`; usage records show `routeKind=local_credential`, `routeSubtype=local_success`, `upstreamModel=claude-sonnet-4.5`.
  - Real Claude Code CLI `2.1.220` against local `9022/cc` with `--tools=WebSearch --allowedTools=WebSearch` passed: session `10c87c84-4b3f-4b74-81e1-de663161621f`, `toolUseNames=["WebSearch"]`, `toolResultCount=1`, no internal leak, latest usage rows local success on `claude-sonnet-4.5`.
  - Tool-name mapping observability now reports total/sanitized/overlong mapping counts.
  - Tool parsing focused matrix passed: direct live validation covered `Bash`, hyphenated names, names with spaces, overlong names, invalid schema property keys, ambiguous normalized `tool_choice`, raw-vs-mapped collision rejection, and schema-key reverse mapping.
  - Current tool-result-only turns now use Kiro content marker `Tool result received.` instead of `"."`; pre-fix direct/CLI reproduced ignored tool_result content, post-fix direct returned `direct-fixed-ok` and real Claude CLI `Bash` returned `cli-fixed-ok` with `toolResults=["cli-fixed-ok"]`; CLI request ids `req_017Ak2o1y98qaae2jLUPueiZ` and `req_01zLtw32ZEke7gsrReKEaStw`.
  - HTML-like output tag analysis refined: [HTML `<br>` output tag contamination](../../../../feature/issues/html-br-output-tag-contamination-20260731.md) has not reproduced unsolicited `<br>` in normal prose across direct, stream, tool-result, history, ambiguity, and real Claude CLI matrices; web-display and explicit standalone `<br>` prompts are legitimate pass-through controls, so no filter is selected without a real abnormal sample or bounded product rule.
  - Production usage anomaly analysis recorded: [Downstream standard usage field over 1m](../../../../feature/issues/downstream-usage-standard-field-over-1m-20260731.md) shows `input_tokens`, `cache_creation_input_tokens`, and `cache_read_input_tokens` can exceed 1m in final/persisted standard usage fields. The current-high-cache cache-creation class now has a focused fix: `finalCacheCreationMaxTokens` defaults to `400000` with deterministic `20000..45000` jitter, applied after input-delta movement and after external-pool uplift. The `/dfcache/team` `kiro_rs_tool` no-reportedUsage class and failure request-estimate standard-field split were later covered by the 2026-08-01 usage standard-field guard focused pass below.
  - Focused cache-creation usage validation passed: `anthropic::cache` `46 passed / 0 failed`; `reported_usage` `46 passed / 0 failed` plus loadtest unit `1 passed / 0 failed`; `usage_projection_final_cache` `2 passed / 0 failed`; `test_stream_final_usage_caps_cache_creation_after_input_delta` `1 passed / 0 failed`; `pnpm --dir ui check` passed.
  - Focused tests passed through scoped Cargo: `test_tool_name_mapping_summary_distinguishes_sanitized_and_overlong_names`, `native_websearch_detection`, `native_websearch_current_official_and_future_version_formats_route_to_mcp`, `literal_search_web_protocol`, `websearch_canonical_detection_and_current_long_history_query_are_exact_for_five_rounds`.
  - Additional focused tests passed through scoped Cargo: `current_tool_result_only_message_gets_content_placeholder`, `history_tool_result_only_message_gets_content_placeholder`, `current_empty_user_message_gets_inert_placeholder`, `test_schema_key_mapping_sanitizes_only_invalid_keys_and_reverses_input`, tool-name mapping/collision tests.
  - `cargo check --all-targets --locked`: pass.
- Full scoped candidate build passed before the tool-result placeholder fix: main tests `1831 passed / 0 failed / 6 ignored`, `kiro_loadtest` `31 passed / 0 failed`, release candidate SHA-256 `46ce4540fc23f121c4cc5f349e4da722db3da04f790fb3ff438b54e6a7129711`.
- Post-placeholder-fix release candidate built and restarted on local `9022`: SHA-256 `6aa907e78f26ce9eda8d36ea30fb104e73981abc05caeeb1f95d7715c2927cff`, PID `13048`.
- 2026-07-31 final candidate static/runtime recheck: Node feature tests `283 tests / 261 pass / 22 explicit skips / 0 fail`; UI and admin-ui typecheck/build plus shared API contract passed; Rust no-default/default all-target tests and release build passed; Clippy emitted `811` warnings against baseline `849`; final artifact inventory passed with `targets=0 reservations=0 target_processes=0 blockers=0`.
- 2026-07-31 current frozen-candidate Claude CLI thinking wire `60/60` passed using Claude Code CLI `2.1.220` and candidate SHA-256 `00b318aa66fa139e876acd88f7472388c7da4358aa2fef21e925c5f240cb27d7`. The first Volta-shim launch failure was isolated to the runner executable path; rerunning with `volta which claude` used the real binary and passed. This closes only the thinking/effort sub-gate; release remains blocked by the active P0/NO-GO matrix.
- 2026-08-01 local exhausted API-key quota guard focused pass:
  - [Local credential exhausted overage-disabled 400](../../../../feature/issues/local-credential-exhausted-overage-disabled-400-20260731.md) moved from implementation pending to focused verified.
  - Startup/reload now loads `credentials`, `credential_runtime_state`, and `credential_account_info` together; fresh `remaining<=0 + credit_remaining<=0 + overage_status=DISABLED` API-key snapshots derive a non-persistent quota guard and are excluded from dispatch/fallback.
  - Opaque `bad_request` / `request_body_invalid` 400 is treated as credential quota only when the selected credential already has that guard; normal generic/tool/image/malformed 400 remains fail-fast.
  - Validation passed: `quota_guard_`, isolated PgSQL manager reload regression `reload_account_info_quota_guard_reselects_healthy_credential`, `bad_request_retry_matrix_bounds_real_provider_http_hits`, `postgres_persists_runtime_config_credentials_stats_usage_and_pricing`, `kiro::token_manager` (`308` tests before adding the reload regression), full Rust all-targets (`1843 passed / 0 failed / 6 ignored` plus `kiro_loadtest` `31/31`), Node feature tests (`283 tests / 261 pass / 22 skipped / 0 fail`), `ui` check, `admin-ui` build, release build, `cargo fmt --check`, and `git diff --check`.
- 2026-08-01 usage standard-field guard focused pass:
  - [Downstream standard usage field over 1m](../../../../feature/issues/downstream-usage-standard-field-over-1m-20260731.md) moved from residual code fixes pending to focused verified.
  - No-full-`reportedUsage` local prompt-cache paths now apply final downstream-standard cache read/write caps for `CurrentHighCache` and `KiroRsTool`, covering the observed `/dfcache/team` class without enabling full projection.
  - Local credential and external pool failure records now keep request-estimate diagnostics in `total_input_tokens`/raw paths and zero downstream-standard usage fields for non-success statuses.
  - Validation passed: `standard_cache_field` (`3/3`), `usage_record` (`13/13`), `usage_projection_final_cache` (`2/2`), `external_failure_standard_usage_fields_are_zeroed_for_all_non_success_statuses` (`1/1`), `external_error` (`4/4`), `cargo fmt --check`, and `git diff --check`; evidence recorded in [Usage standard field guard focused validation](../../../../feature/evidence/usage-standard-field-guard-20260801.md).
- 2026-08-01 Pro Max subscription card focused pass:
  - [Pro Max account card subscription label](../../../../feature/issues/subscription-pro-max-card-label-20260801.md) records the root cause and fix: UI `Pro Max` branch before generic `Pro`, backend `pro_max` key/rank, and Power/Pro Max filter options.
  - Validation passed: `subscription_key_and_rank_distinguish_pro_max_from_pro` (`1/1`), `admin::service::tests` (`31/31`), UI `pnpm --dir ui check`, admin-ui `pnpm --dir admin-ui build`, and `cargo fmt --check`.
- 2026-08-01 current scoped patch final release gate:
  - Evidence: [Final release gate - 2026-08-01](../../../../feature/evidence/final-release-gate-20260801.md).
  - Full Rust default all-targets passed: main `1850 passed / 0 failed / 6 ignored`, `kiro_loadtest` `31/31`.
  - Full Rust no-default all-targets passed: main `1850 passed / 0 failed / 6 ignored`, `kiro_loadtest` `31/31`.
  - Release build passed for both bins; a frozen `kiro-rs` candidate for CLI validation was copied outside `target` with SHA-256 `bca03a67e3744685e19f95e49b7601fd7d744575e421f140a9d895b1a7c8f3a6`.
  - UI `pnpm --dir ui check`, UI `pnpm --dir ui build`, admin-ui `pnpm --dir admin-ui build`, Node contracts `283 tests / 261 pass / 22 skipped / 0 fail`, feature docs, `git diff --check`, Cargo fmt, and build-artifact inventory all passed.
  - Real Claude Code CLI `2.1.220` fake-upstream suite passed: bare-invoke, long-session `5 sessions / 110 turns / 100 tool pairs / leakMatches=[]`, and thinking-wire `60/60`.
  - The thinking-wire validation harness now treats `KIRO_EXPECTED_CLAUDE_VERSION` as optional exact mode and otherwise accepts recognizable CLI versions at or above supported minimum `2.1.197`, recording the actual version in the report.
- 2026-08-02 route-policy config-authority focused pass:
  - [Route policy config authority](../../../../feature/issues/route-policy-config-authority-20260802.md) moved from implementation-in-progress to backend/UI implemented and focused verified.
  - Runtime strategy selection no longer treats `/cc`、`/v1`、`/ha`、`/na` as immutable strategy switches; prompt injection uses per-item `promptInjection.defaults` with longest-prefix `promptInjection.pathOverrides` (route features use `routeFeatures`), cache namespace uses `routeNamespace`, and built-in cache defaults no longer override explicit route configuration.
  - `builtin_routes_follow_runtime_cache_and_prompt_config_matrix` passed through the scoped Cargo wrapper; it verifies `/cc -> no_cache`, `/na -> current_high_cache` shared namespace, `/ha -> current_high_cache` independent namespace, prompt steering only on `/ha`, and local `count_tokens` behavior across all built-ins.
  - Validation passed: full Rust all-targets `1864 passed / 0 failed / 6 ignored`, `kiro_loadtest 31/31`, `cargo fmt --check`, `cargo check --all-targets --locked`, `pnpm --dir ui check/build`, `pnpm --dir admin-ui build`, docs contract, prompt independence/default parity, and `git diff --check`.
  - Frozen candidate SHA-256 `fba89eb1e57947b481f38051341481662ca1c7f927a25c4ec167351cef0fcf77` passed Claude Code CLI `2.1.220` fake-upstream `bare-invoke`, `long-session` (`5 sessions / 110 turns / 100 tool pairs / leakMatches=[]`), and `thinking-wire` (`60/60`) using the real package binary rather than the Volta shim.
  - Tagged as `v0.0.131`: work commit `4981285`, follow-up task registration commit `89cb4fc`, release commit `59b4c26`, tag `v0.0.131`; remote Docker publish failed before image build because Clippy baseline detected one new `src/model/config.rs` bucket warning.
- 2026-08-03 usage cleanup batch-limit and `v0.0.131` failure evidence:
  - Evidence: [Usage cleanup batch limit and v0.0.131 publish failure](../../../../feature/evidence/usage-cleanup-batch-limit-and-release-131-20260803.md).
  - `每批数量` default 250 / max 5,000 implemented across backend, PostgreSQL constraint migration, migration-disabled compatibility guard, `ui`, and `admin-ui`.
  - Validation passed: `cargo fmt --all -- --check`, `cargo check --locked --all-targets`, Clippy baseline `811 <= 849`, `usage_cleanup_request 4/4`, migration test `1/1`, schema guard test `1/1`, cleanup group `42/42`, `pnpm --dir ui check/build`, and `pnpm --dir admin-ui build`.

Active TODO:

1. Observe the three production deployments after rollout without changing the local `9022`
   service or usage calculation chain.
2. Finish first archive batch for old slow-first-token/stream-fluidity analysis.
3. Close the remaining Claude Code/Kiro interop follow-up: verify third-party pool
   discovery/runtime. The current-HEAD CLI dynamic gate, CLI leak warning contract,
   external-pool `supportedModels` canonicalization, and local real-account
   thinking/tool-use cases are closed.
4. Continue candidate rejection observability and model-field display improvements as separate
   follow-up work.

Blocked by:

- External-pool HA P0 `v0.0.133` release candidate itself has no local blocker. The current
  stream pre-output retry fix is published as `v0.0.134`; production observation is post-release
  and must not be claimed before rollout.
- Thinking signature Branch A vs B, image-source matrix, browser follow-up, and broader
  architecture gates remain independent open items and are not part of this P0 release.
- Real third-party pool discovery/runtime remains open. The current local-account
  thinking/tool-use blocker was cleared by refreshing all database balances and selecting
  positive-quota credentials; this is not evidence of a parser regression.

Next target:

- Observe the `v0.0.134` rollout and keep that production observation separate from
  already-published `v0.0.133`; in parallel, verify the real third-party pool
  discovery/runtime combination.
