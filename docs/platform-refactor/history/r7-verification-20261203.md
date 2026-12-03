# R7 调度平台分区验收 — 2026-12-03

默认与无默认特性完整矩阵、正式8项时序、格式、Clippy和UI均已通过；quick21报告、defaults8报告及独立资源补证均PASS，R7完成待本地提交。此前编译/矩阵/时序失败及复核全部保留，不把通过解释为已证明所有失败根因。

基线为R6 `3df1cdca321118d4cba7323f1c534e968d836fb9`，工作树 `2ue_kiro.rs-platform-refactor`，分支 `feat/platform-refactor`。实现与所有验证均在独立worktree完成；本步不推送、不发布、不碰main或现网。Goal工具仍保留旧blocked且无恢复接口，实际完整目标持续推进。

## 实现与冻结范围

R7范围为平台快照桶、请求/预检/模型/场景边界、queue/lease/heartbeat/释放携带Platform、平台有效容量覆盖、按平台容量signal与降级global semaphore，以及O13删除无发布方的dispatch_wakeup订阅。Claude原Redis命名空间和Lua脚本保持；可靠存储任务限流继续共享。当前Platform仍只有Claude，不声称已完成第二平台真实隔离集成。

S2源码冻结记录为 `/tmp/platform-refactor-r7-s2-source-hashes.json`，245个文件复核无漂移；相对R6有14个变更Rust文件。负载使用已构建普通candidate：

```text
/tmp/platform-refactor-r7-candidate/claude-pool
SHA-256 d9b0df61287a5db5f3365fbd8f71c9ac305aa42f6b85f69b6d28c49421d5989f
toolchain 1.92.0，jobs=1，build exit=0，130秒
```

早期只读综合审计针对S1源码；之后唯一源码增量为10k lease释放测试手工`AccountLease`构造补`platform: Platform::Claude`，没有断言改动。S2编译与后续矩阵采用补齐后的同一冻结源码。

## 已完成验证

| 验证 | 实际结果 | 用时 | 证据 |
| --- | --- | --- | --- |
| S2 test no-run | exit0 | 263s | `/tmp/platform-refactor-r7-s2-compile.log` |
| 新增degraded真实PG/Redis回归 | 1通过/0失败 | 3.93s | `/tmp/platform-refactor-r7-degraded-targeted.log` |
| 默认特性完整重跑 | 1373通过/0失败/13忽略，exit0 | 1530.54s | `/tmp/platform-refactor-r7-default-full-rerun.log` |
| 无默认特性完整重跑 | 1373通过/0失败/13忽略，exit0 | 991.76s | `/tmp/platform-refactor-r7-nodefault-full-rerun.log` |
| 原8项正式时序集合 | 8通过/0失败/0忽略，同binary，Redis14 | 71.41s | `/tmp/platform-refactor-r7-timing-isolated-complete.log` |
| UI回归 | 179通过/0失败 | 2.225s | `/tmp/platform-refactor-r7-ui-tests.log` |
| Vite生产构建 | exit0 | 12.99s | `/tmp/platform-refactor-r7-ui-build.log` |
| fmt check | exit0，日志为空 | — | `/tmp/platform-refactor-r7-fmt.log`及current-state结果 |
| Clippy正式基线 | 553 warnings，160 buckets，553≤598，exit0 | 66s | `/tmp/platform-refactor-r7-clippy.log` |
| 普通candidate构建 | exit0，SHA冻结且负载后复核一致 | 130s | `/tmp/platform-refactor-r7-candidate-build.log` |
| quick完整负载矩阵 | 16 scheduler＋5 overload，21报告PASS，runner exit0，清理6项全true | 完整原runner时长 | `/tmp/platform-refactor-r7-load-results-20261203_033706_quick_40920` |
| defaults完整负载矩阵 | 8报告/22阶段PASS，runner exit0，清理6项全true | 完整原runner时长 | `/tmp/platform-refactor-r7-load-results-20261203_041511_defaults_50725` |

模块依赖与协议字面量检查分别仍报告24/13项旧桥，按计划留待R8/R9处理；它们不是“零违规通过”。报告分别为 `/tmp/platform-refactor-r7-module-deps.log` 和 `/tmp/platform-refactor-r7-protocol-literals.log`。

## 原始失败和复核记录

完整通过不覆盖首次失败事实。没有放宽旧断言、扩大timeout、更新golden/快照或把失败加入known清单。

| 原运行 | 失败事实 | 后续复核 |
| --- | --- | --- |
| S1编译，exit101 | 10k释放测试手工lease literal漏Platform字段，E0063 | 补显式Claude字段后S2 no-run完整通过；原日志保留 |
| 默认完整首轮1371/2/13，1557.97s | fence顺序查询返回PostgresTimeout而非Current；early-commit thinking前插入ping，事件索引断言失败 | 同binary各1/0通过2.93s/5.67s，再取得默认完整1373/0/13 |
| 无默认完整首轮1372/1/13，1578.64s | watermark lock wait实际1.003326834s，超过旧250ms附近契约 | 同binary定点1/0通过16.90s，再取得无默认完整1373/0/13 |
| timing首轮7/1，66.30s | 恢复末份额0.066，三轮[23,49,17]，低于旧25%–75%区间 | 两项quality定点2/0，41.71s；这仅匹配2项，不能称8项完整集合 |
| timing第二正式集合7/1，71.35s | 同测试末份额0.016，三轮[20,56,4] | 停止盲重跑，先做源码/运行态审计与只读observer；之后原8项完整集合在Redis14取得8/0 |

原日志 `/tmp/platform-refactor-r7-default-full.log`、`nodefault-full.log`、`timing.log`、`timing-complete-rerun.log`及定点日志全部保留，并列入evidence-index。

fence只读对照证明失败测试、validate/query/flight实现与依赖相对R6逐字节不变，但这本身不确定运行期失败原因。质量失败也没有被简单命名为“随机偶发”或“主机负载导致”。

## 质量失败的可证结论与纠正

质量审计19项函数/region、25,967字节质量算法及7个依赖整文件相对R6保持。R7快照发布广播可达，但不直接写质量/probation；普通获取成功不等待signal，协调等待时可能影响重试时序，现有失败日志没有相关计数，不能判定或排除此间接因素。

原测试恢复轮询只检查streak为0且不在probation，没有持续发送probe，也没验证EWMA、ramp或采样drain。其注释“等待30秒期间成功probe持续压低错误率”与代码不符。该前提缺口为原有行为，不等于已经证明两次失败的实际原因。

Redis15事后文件有27键/14namespace，没有运行到namespace映射，不能把某一组残留质量当成某次失败完整轨迹。此前“64/117=54.7%足以触发再次避让”的因果解释撤回：与同namespace健康候选0比较，中位数为27.35%，生产relative gap为27.35%小于本测试阈值50%，不能用绝对窗口占比推断relative probation。

Redis14单项运行前空库断言、唯一namespace和60份质量观测提供更强关联：该次1/0通过36.81s；5.89–33.69s两池质量完全冻结约27.80s，恢复请求后成功样本才增长；恢复池失败计数最后维持64，末次error EWMA约1.947e-47，延迟839.56ms，对照健康池828.71ms。该次轨迹说明能够恢复，也直接验证等待期间无持续采样；**不证明空库、换Redis库或observer解决了前两轮根因**。observer的只读采集仍有运行开销，未宣称零扰动。

主机load和swap仅保留观测，不作历史因果：2026-12-03T03:37:52Z，10逻辑CPU、32GiB，load14.74/19.09/23.32，swap54802.19/56320MiB。它们没有覆盖原失败全过程。

## 旧契约与审计保护

- 245个tracked Rust文件有基线/当前hash，14个变化，其余逐字节保持；S2冻结245文件无漂移。
- 源码测试属性实际计数1400→1408，8新增。运行binary列出1386项是另一统计口径，不能把词法数量等同libtest运行数量；未改旧cfg/ignore。
- 变更文件431个旧测试全部保留；2310条旧断言数量、顺序及含义保持。22测试断言文字变化严格为显式Claude参数迁移，机械剥离后完全相同。
- 42个旧测试body变化仅平台参数/字段及signal表构造；S1后补的单个手工lease Platform字段另有精确diff证据。
- 48 golden＋4 refactor快照＋2门禁脚本，共54资产，与R5/R6逐字节相同；本次文档候选生成时重新核hash仍全部一致。默认配置快照未更新。
- Lua13段、9个负载runner的静态比较由load-prep报告保存；runner与R0原字节同。既有可核动态对照是R4 quick21PASS，未发现R0/defaults历史动态报告，不伪称已有前后动态基线。

## 负载最终矩阵事实与资源边界

quick目录 `/tmp/platform-refactor-r7-load-results-20261203_033706_quick_40920`已完成：16 scheduler报告、45阶段全部PASS；5 overload报告、18阶段按原verdict独立复核PASS。runner exit0，21报告齐全且注册hash匹配。使用与R4相同的阶段期望和overload profile；R4是可核动态对照，未伪称R0动态基线。

defaults目录 `/tmp/platform-refactor-r7-load-results-20261203_041511_defaults_50725`已完成。此文档候选再次离线独立读取8份原报告：normal、sudden_burst、sustained_overload、burst_with_errors_recovering、heterogeneous_accounts、long_streams_hold_slots、mid_stream_resets、sudden_burst_sustained，报告及22个阶段均PASS、problems为空、stall均0，报告hash全部匹配cleanup登记。runner exit0。long_streams_hold_slots的长短流阶段6632个请求全部200，p95为1392ms；mid_stream_resets的断流阶段92个200/42个stream_error按原期望PASS，不能改写成“全请求成功”。

两组cleanup-evidence分别6项全部true：服务端口19381和mock端口39181均无残留、指定数据库不存在、专用Redis13为空、实例目录已删除、candidate SHA未变。本次额外只读核candidate仍为`d9b0df61287a5db5f3365fbd8f71c9ac305aa42f6b85f69b6d28c49421d5989f`。这些是对应matrix结束时的清理证据，后续单次settle另用自己实例，不混写生命周期。

quick通过的范围必须与使用日志持久化分开：既有scheduler/overload verdict不检查usage dropped或backlog。本轮采样的累计`droppedPersistRecords`从首个overload206增到最后64527；queue_overflow段观测新增62746，末次持久化backlog3675，峰值4160。该计数为进程累计采样，不能当每case独立计数。**因此不能声称usage零损失、所有积压在shutdown前落盘，或cleanup删库证明积压已持久化。** R4也有drop/backlog，现有数据本身不足以单独判定R7回归。完整数值见 `/tmp/platform-refactor-r7-load-quick-audit/summary.json`。

资源方面，21场开始/结束采样进程均存活，heterogeneous_accounts含分类后的100秒settle检查通过，各overload结束RSS低于自己峰值。但旧overload采样未传端口，其“db”类别包含全部TCP（下游keepalive和上游也算入），且结束采样发生在client Agent.destroy之前；不能据此精确计算DB连接，或声称已经验证停流后空闲池回落。R4独立settle也不能替代本轮。

按R4同口径另跑一次原queue_overflow，并在客户端进程退出后0/10/30/100秒独立采样，显式按35432/36379/39181区分PG/Redis/upstream。[资源判定](r7-evidence-20261203/resource-settle.json)PASS：100秒writerAccepted=writerFinished=8588，backlog0，queued/globalInflight/inFlightTotal均0；RSS由before44.16MB、停流0秒73MB降至100秒37.13MB。FD84，其中downstream1、upstream40、PG9、Redis4、other30；保留的连接池连接在既有上限内，不能写成全部FD回初值或上游连接已归零。新增dropped65641明确为非零损失，排空只覆盖已接受记录。

补证为单场突发加100秒观察，不是长期soak，也没有证明SQLx10分钟idle连接过期。最终补证[6项清理](r7-evidence-20261203/resource-cleanup.json)全true；quick/defaults两个临时实例/数据库和Redis13也已清，冻结candidate SHA保持。专用PG/Redis容器保留供R8，其他服务与共享target未动。完整报告索引见[全部报告hash](r7-evidence-20261203/load-reports-index.json)，矩阵概览见[quick](r7-evidence-20261203/quick-summary.md)和[defaults](r7-evidence-20261203/defaults-summary.md)。

## 证据索引

本步证据见[r7-evidence-20261203](r7-evidence-20261203/evidence-hashes.json)，详细本地索引`/tmp/platform-refactor-r7-verification-candidate/evidence-index.json`记录日志/审计/状态来源。主要审计目录为：

- `/tmp/platform-refactor-r7-readonly-audit`：测试、断言、54资产与综合语义。
- `/tmp/platform-refactor-r7-fence-failure-readonly`：fence字节级调用链对照。
- `/tmp/platform-refactor-r7-quality-failure-readonly`：质量源码与恢复前提。
- `/tmp/platform-refactor-r7-quality-observation-audit`：60份轨迹分析、多namespace纠正、主机观测。
- `/tmp/platform-refactor-r7-load-prep`：冻结binary和原runner/完整矩阵边界。
- `/tmp/platform-refactor-r7-load-quick-audit`：21报告/原阈值及usage/resource局限。
