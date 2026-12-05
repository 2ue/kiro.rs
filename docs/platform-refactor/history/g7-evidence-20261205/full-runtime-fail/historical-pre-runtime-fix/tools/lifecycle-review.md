# 最小负载工具补修与冻结

两个工具缺口已修补，**13项纯Node测试通过，源码与候选未改**。本报告不代替后续完整full动态门禁。

## overload排空观测

`overload-probe.mjs` 使用新增 `lib/overload-drain.mjs` 状态器。在原90秒drain窗口（有原case override时沿用原值）内等待至少五次连续真实空闲观测：business open0、client attempts0、ready200且queue/global/pending全0、mock200且upstream0。每个计入样本的请求开始和完成单调时间都落在drain范围；pre-drain在途观测与截止后完成观测不能计入。timeline新增起止单调时间及ready globalInFlight，drainEvidence保存原截止和达标时间。

一到原截止仍未满足，记录abortedReason交给**未经修改的原verdict**判失败。之后join已有sampler或最终GET即使读到全0，也不能冲掉到期失败。没有在截止之后继续接受业务完成结果；原profile、重试、90秒deadline和checker保持。提前完成时只在同一窗口内多采足够的空闲样本，避免原尾窗混入负载期。

## B2管理操作与恢复

`lib/b2-management.mjs` 封装原JSON请求：setup/restore阶段30秒，对齐既有curl；measurement/drain仍5秒。业务request15秒、饱和10秒、三连续观测、p95与成功率policy均原字节保持。每次操作记录phase、step、method/path、目标角色、开始/耗时、deadline、HTTP状态和outcome，错误包括阶段、步骤、method/path和errorName。请求body与凭据不进入证据，POST失败不重试。

恢复使用真实GET accounts返回的active集合做双向ID比较，并检查重复ID和enabled。生产查询已有 `deleted_at IS NULL`，本轮临时账号软删后从active集合消失是预期，不把其作为原账号强行保留。missing/unexpected/duplicate/enabled变更与原/现ID均写入cleanup.accountPopulation，任何不一致保持FAIL。

## 验证与冻结

实际命令 `node --test scripts/loadtest/tool-lifecycle.test.mjs scripts/loadtest/mixed-platform-contract.test.mjs`：13 PASS、0 FAIL、0 skipped，281.303291ms。新增5项纯工具测试覆盖：pre-drain与到期后空样本拒绝、真实在途/缺字段复位、五连续样本、setup/restore与观测期限分离、错误路径与POST单次执行、对称账号集合。它们不启动HTTP服务；既有8项B2合同测试保持通过。

两入口 `node --check` 和 `git diff --check` 通过。最终源码冻结335文件逐项hash零漂移；candidate实际SHA保持 `96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7`。原overload checker、case定义/scale/wrapper与B2 policy哈希保持；原full三项JSON/log/CPU/settings共12文件哈希保持，原FAIL未改。冻结清单及每文件SHA见[tool-lifecycle-fix-freeze.json](tool-lifecycle-fix-freeze.json)。

主线随后冻结全部运行输入并完整跑一次full，无需Cargo。本轮没有修改prod/src，没有访问运行资源或启动服务/数据库/网络。
