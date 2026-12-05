# 恢复时序夹具最终只读复核

**夹具修正后的精确单项1/1与时序矩阵8/8通过；生产候选与生产源码保持。** 原恢复预算、同步和公平性断言均在成功测试中执行通过，但成功日志捕获了诊断输出，未展示实际每波命中数，本报告不补造数值。

| 验证 | 结果 | 测试耗时 |
|---|---|---:|
| 修正后精确恢复单项 | 1 PASS / 0 FAIL | 38.24秒 |
| 修正后完整时序矩阵 | 8 PASS / 0 FAIL | 73.94秒 |
| 修改前默认完整 | 1686 PASS / 0 FAIL / 13 ignored | 1022.26秒 |
| 修改前无默认完整 | 1686 PASS / 0 FAIL / 13 ignored | 1270.37秒 |

## 同步前提与恢复断言

重新逐令牌核对原12个assert，全部按原顺序保留；原函数外所有字节相同。80×500毫秒自然TTL等待块逐字相同，三轮恢复各256、双方末轮承流及25%–75%区间保持。

两次修正后成功完成意味着以下可执行前提均通过：恢复前明确assert mock.failures==64；有界最多8个真实调度setup波不跳过注入；每次同步取得全部32质量/probation任务许可，随后实际双方inflight/global、服务queue与pending release全0才返回；每恢复波原256成功结果断言通过，新增mock失败数前后相等断言也通过。因此三波都没有新增注入失败，末轮恢复池命中在64–192（含边界）范围。没有写入伪造质量样本，没有直接清健康罚分。

质量采样为best effort，超32任务允许丢弃；拿全许可仅证明已接受任务完成，不能称所有mock命中都落一条样本。实际sample_count与hits/failures本来有eprintln，但两份成功日志默认libtest capture，均无任何recovery phase/wave诊断行。故无法独立列出用了几个setup波、各波实际分配、各池sample/latency/TTL数值。源与PASS能够证明断言成立，不能冒认已留原始数值追踪。未为展示输出重复运行Cargo。

存储边界：现有cargo-env显式强制storage测试；integration_test_url在required情况下缺URL会panic。运行时长38.24秒也符合原自然TTL路径而非无存储立即返回。成功stdout没有环境dump，因此本报告依据既有执行上下文与强制规则，不把单独一条ok当作任意环境下无skip保证。

## 身份与完整门禁范围

当前335文件最终冻结逐项hash零漂移，相对双完整时的source-hashes仅 `src/dispatch/tests/health.rs` 变化。测试文件SHA `57a5a4b4f3830017f6e8e116fc27d300323a3fd2bf22001989d67bc9c9d65ce5`，生产候选实算SHA `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87` 保持。

双完整1686/0/13发生在夹具setup修正之前，该时序测试在两套完整中属于ignored。修正之后验证为精确1/1及完整时序8/8，生产字节不变。**不声称最终夹具源码已重新执行两套完整测试。** 原7/1和精确0/1失败日志继续保留，不改判。Clippy-after-fixture由父会串行管理，本轮不运行或推断；full i未在本审查中访问或判最终结果。

本轮仅只读源码、日志与哈希并写两份报告，无src/断言变更、Cargo、测试、服务或资源操作。结构化结果、SHA与证据边界见[timing-recovery-fixture-final-review.json](timing-recovery-fixture-final-review.json)。
