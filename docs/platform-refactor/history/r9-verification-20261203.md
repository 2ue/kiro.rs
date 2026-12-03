# R9 强制检查与最终本地验收

2026-12-03，基于 R8 `7f7a712d`，仅在 `feat/platform-refactor` 独立 worktree 实施。**全部可执行本地门禁已通过，A13 当前与1.0.19完整六场对照字段一致，219行本地核销完成；本地差异、链接、冻结与资源核对均通过，代码及验收已提交`46bfd70c`，归档格式修正另记；远程CI与发布未完成。** 本轮不推送、不打 tag、不发布，不修改 main 或现网。

两个原检查器保持原规则，CI 在 fmt 后无条件执行 `--enforce`，当前依赖与协议字面量均为零。共享认证保留 common 归属，usage 累计与来源选择归 dispatch、协议读写归 adapter；十份 SQL 原字节外置且迁移 checksum 不变。扩展语义审阅发现的 keepalive、usage 槽位、debug 字段和管理端点尾项已收口。实现取舍及原失败见[检查点](r9-implementation-checkpoints-20261203.md)，优化追溯见[清单](r9-optimization-trace-20261203.md)。

## 冻结与常规门禁

S3 清单覆盖 260 个 Rust/SQL 文件，清单 SHA256 为 `3cb1f3c073fef37af790b831072015a2fe011a0dac62ec930dd917eda552257d`。运行候选 `/tmp/platform-refactor-r9-candidate/claude-pool` SHA256 为 `fa53dfd70b00f621c1d3df1886fd8483aaa98d576e83cce9eb5a33cf8294d7b4`，后续负载及 CLI 显式复用此文件，不自动构建。

| 门禁 | 最终 S3 结果 |
|---|---|
| 默认完整矩阵 | 1373 passed / 0 failed / 13 ignored，测试 823.99s |
| 无默认完整矩阵 | 1373 passed / 0 failed / 13 ignored，测试 948.48s |
| 原独立时序八项 | 8 passed / 0 failed，78.00s |
| 定向回归 | 63 passed / 0 failed，43.06s |
| Clippy | 549 ≤ R0 598，159 buckets |
| 无默认生产 check | 成功，7.79s |
| fmt | 成功 |
| UI | 179 passed / 0 failed；生产构建成功，Vite 3.83s |
| 两强制检查 | 0 / 0；原检查器规则未改 |
| 普通 debug 候选构建 | 成功，86.62s |

Cargo 串行、jobs=1、Rust 1.92.0，复用共享 target；完整矩阵使用真实专用 PG/Redis、`REQUIRE_STORAGE_TESTS=1`。表中测试时间与 runner 墙钟时间口径不同，原命令、墙钟及日志哈希见[执行结果](r9-evidence-20261203/s3-local-gate-results.json)。没有重跑已通过的常规门禁。

相对 R8，1408 旧 tests 一对一保留，6704 个测试断言与 6832 个全源码断言保持，无 ignore 或属性变化。58 项保护资产及 171 条 usage fixture 原字节一致。十二个最终增量文件完成准确委托内联和语义复核；219 行迁移表已有实际落点及阶段证据。详见[静态审计](r9-evidence-20261203/s3-static-audit.md)、[测试不变量](r9-evidence-20261203/s3-test-invariants.json)与[文件迁移表](../04-文件迁移表.md)。

## A12 负载与持久化

quick → defaults → full 按原矩阵串行运行，使用受控合成上游及真实代理、PG、Redis。批次 `/tmp/platform-refactor-r9-load-batch-s3-s2-20261203` 于 2026-12-03 07:21:29Z 至 10:37:35Z 完成，status=passed、exit=0；未修改场景、阈值、timeout 或原判定。**共 66 场景 / 209 阶段全部原 PASS，每组六项清理全部通过，260 源码、五项输入与冻结二进制零漂移。**

| mode | 调度场景/阶段 | 开环场景/阶段 | 总场景 | runner 秒 | 清理 |
|---|---:|---:|---:|---:|---|
| quick | 16/45 | 5/18 | 21 | 2087.0 | 6/6 |
| defaults | 8/22 | 0/0 | 8 | 772.7 | 6/6 |
| full | 20/62 | 17/62 | 37 | 8502.2 | 6/6 |

[最终独立审计](r9-evidence-20261203/load-final/README.md)已重核 105 个审计产物、66 份原报告与对应副本 SHA；22 份开环报告在副本按原 verdict 重放全部通过，八个原 100 秒资源硬判重算全部通过。摘要、原报告 hash、资源数值及归档核验见[归档清单](r9-evidence-20261203/load-final/archive-manifest.json)。原报告与大日志仍留 `/tmp`，没有用重放覆盖原结果。

A12 与 R0 前基线的对照沿用既有判定口径：九个负载调用链文件与 R0 原字节一致，旧14章记录 quick21/defaults8/full37 全部通过。历史 `/tmp` 原报告已不存在，因此只能追溯文档签字与相同 runner，不能称同输入旧/新二进制性能 A/B。逐项核验见[A1–A16只读对照](r9-evidence-20261203/acceptance-review/README.md)，该报告为 A13 完成前快照，最终状态以本页为准。

full 的 long_stream_sessions 为 20 会话×30 轮=600 次，全 200，持续 906973ms；mixed_chaos_soak 的九个 chaos 阶段及恢复均齐，恢复 959/959；everything_at_once 的 storm 成功率 95.6% 超过原 85% 门槛，恢复 1019/1019。三个长场景末 RSS/FD 分别为 32.34MiB/67、32.23MiB/54、32.25MiB/50，原资源硬判通过。终态结论依据原 sendOne 分类聚合，不宣称逐响应原字节重放。

| mode | late 末 accepted/finished | late 末 backlog | 本进程累计 dropped | 明确最终 timeout 批/记录下限 |
|---|---:|---:|---:|---:|
| quick | 41718/38472 | 3246 | 59832 | 18/1133 |
| defaults | 21681/18010 | 3671 | 3618 | 3/192 |
| full | 121292/121292 | 0 | 253898 | 20/1280 |

三个 mode 是不同服务进程，累计 dropped 不跨组相加，也不把各 case 累计值相加。quick 原开环末 backlog=3438 与 late 末 3246 是不同时间点。晚期观察共 1839 行，含六条采样错误；没有精确客户端退出锚点，不能称退出后 100 秒或 shutdown 最终状态。full 最后三个有效样本的 accepted=finished、backlog=0、dropped=253898 稳定；quick/defaults 未取得终结排空证据。

原调度 PASS 不覆盖全部持久化损失。writer 在成功或最终放弃后都会增加 finished，因此 accepted==finished 仅证明已接受记录终结排空，不等同全部成功落盘。日志按幂次节流，明确 timeout 记录数只是下限；cleanup 删除数据库也不证明已落盘。原开环末资源采样早于 agent.destroy，不能冒认客户端退出后完整资源回收；八个 scheduler 资源硬判按原 100 秒规则独立报告。

[超时关联审计](r9-evidence-20261203/usage-timeout-causality.md)确认热 writer/INSERT、连接池、锁与配置持久化路径保持 R8 实现，schema 资源展开后整个原文件逐字相同；platform 写入增量已来自 R6。现有日志不足以确认 timeout 根因，亦未做同输入 R8/R9 性能 A/B，不据此保证所有间接影响为零。五秒限制覆盖整批事务 future，不能等同单条 SQL 服务端耗时；`dropped` 精确表示应用记为放弃，COMMIT 响应附近取消的记录若无逐 ID 服务端核验，物理是否写入仍有不确定性。

## A13 真实客户端

真实 Claude CLI 2.1.280 对受控合成上游的当前候选与 1.0.19 **两组六场全部 PASS，每场 usage 完整关联，两组六清理通过，比较器全部语义字段相同**。旧版来自 `claude-v1.0.19` 解引用 commit `6ed4599d6a5f862fdbd1c629693d2a0958e095b0`，单次构建后冻结；两版使用同一 native CLI、同一 mock、显式相同策略与串行资源，各自独立随机数据库。证据见[最终对照](r9-evidence-20261203/cli-final/README.md)。结论只覆盖这六场受控场景，不冒认真上游、签名 thinking、Gemini 账号或所有行为/性能等价。

首轮在六场景前 HTTP400，两账号创建和 runtime PUT/GET 已成功；原日志有运行配置持久化 5001ms 的线索，但旧工具未保存 HTTP 响应正文，具体原因未确认。原报告与原 5/6 清理结果保留，独立 lsof 已确认两端口无监听。随后 runner 仅补充 HTTP 错误正文和 LISTEN 判断。第二轮六场中 normal 因 json+verbose 事件数组被旧 parser 漏采而 FAIL，其余五场 PASS、六项清理通过；原结果未追溯改写。

修正 parser 并冻结同一 2.1.280 native CLI 后，当前候选第三轮 normal、stream、tools、long_stream、disconnect 五场 PASS，failover 的单请求 usage 取证 FAIL，六项清理通过。原报告 `/tmp/platform-refactor-r9-cli-evidence-glaebcz8/report.json` SHA256 `242ceea7337287662e83390a875ef7824f682d594295bab556f1488b764b8ffe` 保留；没有拼接不同轮次为六场通过。

第三轮 failover 上游在 15:53:48.555Z 开始，确有不同账号 500→200，CLI 终态 success；工具却取到 createdAt 为 15:53:47.749Z 和 15:53:47.775Z 的前一 tools 场 usage。真实 failover 的 createdAt=15:53:48.578Z、跨两账号 attempts=[500,200] 记录随后落入 long_stream 的采集结果，而该场上游在 15:53:49.450Z 才开始。runner 只要发现任意未见 ID 就结束轮询，未排除前场延迟记录，亦未等齐 tools 的三条记录；这解释取证归属错误，不能将原 FAIL 追溯改为 PASS，也不能把该失败直接判为生产换号回归。

最终 v3 runner 用每场 capture 的随机 marker 枚举代理入口请求 ID 全集，停止 capture 后要求同 session、零丢事件、连续序号及计数一致；随后逐 ID 精确查询 usage，每个请求恰好一条同 endpoint/stream 记录，并核 attempt 数量、状态与账号。原 verdict/inspect_output AST、mock、切号单记录断言、CLI策略及 timeout 保持；tools 三条、disconnect 两条均收齐。原 15 秒为轮询 deadline，单 HTTP 另有 10 秒 timeout，不能称严格墙钟上限。

| 场景 | 当前 / 1.0.19 | 每版入口请求 / usage / 上游attempt |
|---|---|---|
| normal、stream、long_stream | PASS / PASS | 各1 / 1 / 1 |
| tools | PASS / PASS | 3 / 3 / 3；两次Read配对 |
| failover | PASS / PASS | 1 / 1 / 2；同一usage含跨账号500→200 |
| disconnect | PASS / PASS | 2 / 2 / 2；流断开后非流恢复 |

当前报告 SHA `9372ed0cb942379f57e0913ae0395b30ca200cb42538eef11f16ea633e1af152`，旧版报告 SHA `0a5e92826b1de0e73bc43bfa64232516515146749a74ca61cd04e7c345496fa3`；[比较报告](r9-evidence-20261203/cli-final/comparison.json) SHA `b35ad385f2ed25ae7e5447604f144137107bfc6c5419e0a9c2388da16e50975d`。100秒末当前 RSS36.36MiB/FD36，上游连接0、排队/在途/待释放均0；两版资源、PID、清理与完整性详见[汇总](r9-evidence-20261203/cli-final/summary.json)。capture增加观测开销，不用于性能结论。原始capture/日志随owned目录删除，冻结代理/CLI前后hash一致。

219行迁移最终核销见[本地核销清单](r9-evidence-20261203/migration-final-local-closure.json)：206行既有阶段/定点证据、12行R9最终本地证据、R212按已接受范围延期G1；不把延期伪称文件已创建。48golden、旧断言、58保护资产、171usage fixture及源码冻结保持。

## 未完成项

本地验证及最终轻量核对已完成：diff通过，两原checker0/0，260源码零漂移，48份Markdown的935本地文件链接有效（不含锚点/远程URL）；四测试端口无监听、Redis13空、owned CLI临时库均不存在。证据见[最终核对](r9-evidence-20261203/final-local-precommit-checks.json)，由本提交归档；未重复Cargo或负载。远程同 commit 完整 Quality Gate、真实 tag 和双架构镜像尚未执行；发布清单见[待审材料](r9-release-readiness-20261203.md)。第一期发布前置及 G3 真实账号/样本不以本地合成测试冒认完成。

归档说明：`46bfd70c`暂存检查发现新增patch上下文/展示日志行尾空白，但执行顺序失误继续提交。随后保原patch解压字节及hash、只清两份展示日志尾空白并分别记录原/归档hash，不扩大.gitattributes例外；修正后的暂存diff与相对R8整批diff检查通过。独立动态复核确认两版各9个入口请求/10次上游attempt，六场字段差异为空，见[独立动态审阅](r9-evidence-20261203/cli-final/independent-dynamic-review.json)。
