# Typed control 的 17 个消费边界

对应隔离分支 `codex/global-pool-screening-20261206` 的实现检查表。这里说明静态控制路径，不代替运行测试；最新实际测试收据、失败历史和发布门槛放在 `/root/ops/kiro-pool-screening-research-20261206/`。未完成全部测试与独立复核前不能发布。

所有控制共享 `InferenceAttemptBudget.pool_screening` 中的 `RequestPoolScreening`，类型为 `PoolScreeningControl`。控制不能靠公开错误正文重建。首个 gate 在实际选号后执行；真实 API、签名修复、MCP、外部发送都另有同步 reserve/fence。转移只有一次，目标集合单调收缩；原 body、route permission、请求ID、配置Arc、总预算、调度deadline、工具30秒窗口均保留。

| 编号 | 消费边界 | 实现处理 | 对应运行用例 |
| --- | --- | --- | --- |
| C01 | `handlers::maybe_raw_external_direct_response` | External outcome 的 Control 转成带 typed extension 的 Response，入口从 extension/预算恢复；strict direct 的 local hard permission 为 false | presend_wire_matrix 的 strict/raw、external upstream refusal 的 strict已有状态测试 |
| C02 | `maybe_raw_external_preflight_response` | Control 独立终止当前source，既不伪造 capacity final error，也不落技术rescue classifier | external_to_local_real_route_and_lock、upstream_external_refusal_transfers_only_before_public_commit |
| C03 | `RawExternalPreflightDecision/Failure` | 风险在 ExternalPoolForwardOutcome::Control 分支先处理；原普通技术 CapacityRescue 保留 | 原始/normalized 双模式presend矩阵与真实E→L |
| C04 | `request_entry` raw continuation与最外层循环 | response extension或budget pending恢复同receipt；drop source response/lease→mark handled→交接usage owner→同body/runtime再入，最多一次 | presend_wire_matrix、runtime_snapshot_survives_hot_update_barrier、enabled_fee_transfer_wire_and_final_cause_matrix |
| C05 | `ExternalFallbackContext::direct_policy_response` | Control 保留 extension，先于普通finalerror公开映射；strict硬route在policy创建时固定 | normalized/raw strict presend矩阵 |
| C06 | `route_policy_response` | 仅使用原route允许侧，免检不扩权；Control独立返回，不拿风险fallback绕过route | presend_wire_matrix restricted route |
| C07 | `local_pool_preflight_outcome` | 新Control outcome直通，流/非流均显式匹配；不由429等技术rescue开关决定风险方向 | external_to_local_real_route_and_lock、external_risk_target_local_keeps_third_same_side_attempt |
| C08 | `fallback_after_local_error_outcome_at_stage` | 第一项读取budget.pool_control，随后检查permitsExternal；最后才技术error classifier | risk_target_external_failure_never_returns_local、upstream_local_refusal_handoff_preserves_hold_and_fee |
| C09 | 本地call wrappers与provider | gate返回typed anyhow；map_provider_error优先提取Control；目标L不保留Eattempt，不走反向handoff | API/MCP/signature revocation、third_same_side_attempt、presend矩阵 |
| C10 | `handle_stream_request` 初始派发/parsed preflight | 每个External outcome穷尽Control；本地typed error映射带extension返回入口 | stream presend、MCP/model-driven presend、local precommit refusal |
| C11 | `handle_non_stream_request` 初始派发/parsed preflight | 同流式；body read中的policy_interrupted仍保存控制，不能降成普通读流错误 | nonstream presend、实际L/E源风险转移 |
| C12 | payload/cache-point技术重试catch | 所有fallback_at_stage先控制优先；同步send fence阻止source重发；不重建rules facts/config/budget | 全量payload/cache-point/signature既有回归与热更新快照 |
| C13 | last-chance local rescue | caller先检查typed控制；targetL走正常L AcquireMode和原同侧retry，不套1次技术救援预算 | external_risk_target_local_keeps_third_same_side_attempt，真实L1/L2失败→L3成功且E0 |
| C14 | rescue classifier / budgeted_local_rescue | 调L前permitsLocal检查；普通classifier不授予风险方向；targetB失败绝不回A | risk_target_external_failure_never_returns_local、external_to_local_real_route_and_lock |
| C15 | precommit stream retry | 下次调用前仍同budget/frozenconfig；External Control在passthrough前提取；source precommit可安全转移，已公开提交不再转移 | committed_local_refusal_cannot_transfer、late_model_driven_refusal_keeps_terminal_accounting、真实E start-only |
| C16 | `external_passthrough_stream` | 有Control显式返回带typed response，绝不字符串SSE伪success；publiccommit后的错误在原流脱敏终止 | committed_external_refusal_persists_scoped_hold、headers_start_and_ping_commit_without_semantic_output |
| C17 | MCP/WebSearch/model-driven三层包装与early-commit ready | provider保留typed；WebSearchFailure/control、SearchExecutionError、DriveError均携带原对象；ready通道有Control，未commit交回入口；工具真实send/执行和publiccommit禁止跨池重放 | mcp_and_model_driven_presend_transfer_are_typed、late_model_driven_refusal_keeps_terminal_accounting、MCP revocation、external headers/start/ping与真实E风险矩阵 |

## 资源、计量与配置校验

- 账号在gate期间停用/模型或route变更：selected dispatch fence释放并排除该id，在原side尝试其他合规候选；无send不占预算、无健康惩罚。选择次数受原候选数量与排除集合约束。`skip/selected_dispatch_revoked`和真实发送分开记录。
- 源实际上游拒答的真实attempt/usage归入bounded sourceEvidence，风险source不写终态charge；target唯一final owner写usage。对外错误不含规则名、供应商/URL、账号或原文。
- fee实际match与terminal拒答投影分开；风险handoff及普通重试开始调度（包含目标0send）即清source替换response资格，保留历史匹配。正常目标response只投影usage，目标429/502/流错误不被source拒答改200；progress usage预览不冻结最终raw。
- Explicit模式的外部precommit技术失败（含零fee）先存入请求级暂存，不进入UsageRecorder/KeyLimiter；目标独占atomic final claim。成功SSE按实际Content-Type交给body结算，终态错误才flush暂存。取消时目标guard或budget Drop兜底，源attempt/raw与最终目标结果合并，Legacy保留旧替换合同。
- 外部目标在权威快照/队列/headers尚无body guard时，由ExternalPreResponseUsageGuard结算ClientDropped；内层补实际pool id/name、selected_not_sent与真实发送区分，取消不再写中间行，也不计账号健康失败。
- 计量回归不仅检查最终同ID单行：`explicit_off_technical_rescue_fee_uses_final_target_raw`以fee on/off、流/非流、正的手工价格直接断言Redis KeyLimiter的Tokens/CostUsd增量等于最终行；`explicit_off_fee_retry_zero_send_keeps_technical_terminal`覆盖唯一候选与预算1/4，`explicit_off_fee_rescue_zero_send_queue_and_cancel_settle_once`覆盖真实E429后L队列满/取消，`external_risk_target_header_cancel_has_one_exact_owner`覆盖真实L拒答后raw E等待headers取消。以上最新组合测试结果须以同源码运行收据为准。
- admin presence-aware patch按rule id保留省略动作与可空字段；nullnamespace/global拒400；持久化missing global为Legacy；显式新装Off。runtime写事务串行merge，避免旧客户端部分更新恢复旧scope。
- 最终发布需：同源码完整Rust存储回归无跳过、旧规则编辑与完整GET→PUT通过、UI构建/浏览器验证、17点独立复核、源码sha256清单。任何一项未完成均保留阻断状态。
