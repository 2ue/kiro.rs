# runtime 修复与单worker回归只读复核

结论：**限定此次runtime产品diff未发现新增可证生产缺陷；单worker回归具备有效持锁save、并发reload和runtime进展断言。** 线程名检查只用于区分此次明确命名的fallback runtime，不能被解释为唯一runtime ID或全部PG行为正确。

当前 `src/config/runtime.rs` SHA256为 `bb321654253a9dd5cf03b80d0be47483301ea0333e2d120bf38a9857fbe50524`，与冻结相同。候选实际重算为 `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87`。本轮仅阅读diff、源码和现有真实日志，写本报告与 [JSON](runtime-fix-readonly-review.json)，不修改产品、不运行Cargo/测试、服务或资源。

## 实现检查

public update/reload分别在runtime.rs:95、120通过run_config_mutation进入MultiThread `block_in_place`，之后private inner才在:99/:127取得mutation。因此锁竞争发生在Tokio已交出worker的范围内，原postload Redis reload阻塞worker的路径被覆盖，而不是只把持久化future放到blocking。

PG桥:219在当前MultiThread Handle上block_on；调用者只有上述两个inner，均已进入blocking边界。原5秒timeout、锁覆盖验证/保存/安装与监听顺序不变；save失败仍在install之前返回。无runtime和current_thread fallback语句保持，无新async API/线程/调用点。current_thread依赖同一原runtime任务时的原同步限制未被本补丁解决；main生产入口明确MultiThread，不能由独立future fallback通过外推该模式进展。

## 单worker回归实际覆盖

1. update经spawn在唯一worker运行，update_inner已持有mutation后调用fake save；save_started在save内部发出，且zero-permit Semaphore在心跳完成前不释放，因此“保存pending且持有mutation”有代码保证。
2. 收到save_started才spawn另一个reload task。该task先notify entered，随后无await地直接进入同步reload。主测试收到entered后才启动heartbeat；heartbeat完成时断言update和reload均未完成。reload按生产实现必须获取同一mutex，因save尚未释放而序列化。
3. 独立原runtime heartbeat实际yield四次并等待10ms timer，然后主任务才释放save。update和reload在外层1秒期限内完成，验证最终port与Updated→Reloaded通知次序。旧实现若reload直接阻塞唯一worker，会妨碍heartbeat；5秒持久化保护释放锁也超过此1秒门禁，不能假装通过。
4. 该测试的entered标记位于reload_inner取得mutex前，**不是停车钩子**，不能精确声称某纳秒OS线程已在parking_lot停住。有效证据是持锁状态、并发调用顺序、pending断言与最终liveness/order；不把源码推理写成实际锁等待trace。
5. fake持久化内部spawn小任务并记录worker名，与调用runtime spawn任务名比较。线程名不是唯一身份；它能识别本次显式命名为runtime-config-storage的fallback，却不能单独证明任意两个同名runtime为同一个。生产源分支直接使用当前Handle是同runtime选择的依据，回归的进展/通知断言是行为依据。
6. fake没有真实PG、socket或数据库锁，无法证明所有SQLx driver状态。实际postload内嵌B2仍须独立通过；该测试不替代它。

无runtime回归还实际验证保存/读回及save失败不变更快照Arc/generation/通知；current_thread回归只检验其独立future原fallback功能。

## 已读到的实际门禁

- `runtime-fix-gates/runtime-targeted.log`：6通过、0失败，0.04秒，含全部原3项与新增3项逐条ok。
- `runtime-fix-gates/full-default.log`：已完成1686通过、0失败、13忽略，1022.26秒；六个runtime测试均逐条ok。
- `runtime-fix-gates/clippy.log`：549，仓库baseline573，未增加基线；build、无默认生产check与fmt已有完成日志。
- 独立B2 h `mixed-runtime_fix_20261205_h-results`：6阶段PASS，lifecycle exit0、cleanupAllPass=true，六清理均true，候选SHA相同。
- **新timing.log为7通过、1失败**，不能写成新候选时序全过。统一脚本set-e在该失败处停止，未据此推断无默认完整已跑。该事实已即时通知主线；本runtime审查不越范围诊断它。
- full i在交接时仍运行；本报告不宣称其内嵌B2或总full通过。原d/g失败与B15 CLI两项失败保持。

源码、各日志快照SHA和独立B2 lifecycle原数据在JSON内。findings=0是限定产品diff审查结论，不等于G7全部验收完成。
