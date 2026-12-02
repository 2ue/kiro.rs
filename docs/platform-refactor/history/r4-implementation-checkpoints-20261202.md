# R4 实施检查点（中间历史）

2026-12-02，独立 worktree `2ue_kiro.rs-platform-refactor`，分支 `feat/platform-refactor`，基于 R3 `68602649`。本文件记录中间事实，不能代替最终 R4 验收。最终验收见 [R4证据](r4-verification-20261202.md)，当前状态见 [PROGRESS](../PROGRESS.md)。

## 实现范围

响应模型、usage codec、原始 usage patch、流语义、错误分类/渲染、提前提交通道、诊断摘要与流历史清洗进入平台接口及 Claude 实现。`common/contracts` 保存纯值；捕获、IO、调度及整形副作用留调用层。生产 SSE 编排进入 `dispatch/stream.rs`，共享逐行解析；history 接收并缓存 parsed 事件，保留0到多个输出、thinking原子释放及1MiB限制。

实际输出点以O(1)邮箱传递分片摘要，guard只取一次；前缀、普通drain、EOF、错误及保活9个输出分支逐项审核。EOF按最终物理行跨度核对缓存，避免残片接合成事件时复用失效JSON。多data逐行/joined是不同协议输入，各保一次初始解析；生产改写延迟joined刷新，仅history消费前物化。非法UTF8诊断单独缓存，不进入usage、计费或流语义。

## 不变量证据

- 独立SSE oracle创建于O6改写前，48组合。冻结SHA256：`faab3cad3120968d0a57577e25c573b349fcfb38603efe1d45df570f1d4e6114`，没有更新期望。
- R3 HEAD八个旧文件的486个含断言函数、2539个断言宏均匹配；`account/tests.rs`旧885413字节仍是当前文件前缀。原即时writer测试模块保持原文。
- 新响应生产禁止反依0、新核心具体adapter依赖0、dispatch新协议字面量0。全仓49/10仍是R5–R9过渡项，未宣称全仓清零。
- 固定Cargo与RUSTC1.92.0、共享target、jobs=1与单测试线程。没有推送、发布、修改main或现网。

## 中间验证

| 检查点 | 真实结果 |
|---|---|
| 首批oracle与纯值 | oracle2通过；parser/history/model/early/usage45通过；golden/zero/history49通过；旧流式回归17通过 |
| 完整默认72746 | 1336通过/0失败/13忽略，1088.98秒；在最终死桥清理和慢路补丁之前 |
| 首轮Clippy | 703>598，超限基线还原；删除无用桥、收窄测试兼容路径后585≤598 |
| 清理后完整默认3482 | 1337通过/0失败/13忽略，1091.65秒；在O6慢路补丁之前 |
| O6慢路补丁 | oracle/legacy/384组诊断3测试通过；相关72项定向全部通过 |
| O6后Clippy | 586≤598，136 lint/file buckets，1分56秒 |
| O6 CPU短测 | 16896事件/模式，输入哈希、输出2305024字节与估算38912相同；CPU(user+sys)1.02秒→0.73秒。debug单轮处理链，不含最终yield guard，不代表端到端改善 |
| UI | 179通过/0失败；构建23.90秒；UI源码未变 |
| 最终默认首轮17783 | 1344通过/4失败/13忽略，832.65秒；保留失败，不作为验收通过 |

新增测试编译期间曾修复CacheUsage没有Serialize、snapshot返回Option的类型错误；两个新增测试预期曾误解原空白finish_reason提交规则和OpenAI choices首输出规则，已按旧实现修正。没有修改旧断言或快照。

## 四项失败的定位

`account_non_stream_response_after_dispatch_deadline_is_not_cut_off`得到`account_deadline_exceeded`、空attempts且没有pool，属于发送前截止；同冻结二进制定点复测通过。相关deadline/PG快照/Redis准入/发送路径与R3逐字节一致，非流式请求不经过新SSE/early选择。具体哪个准入操作耗尽300ms没有计时证据，不能归因于主机负载。

三个PostgreSQL清理测试在四项串行复测中仍失败：批次幂等、writer guard竞争、locked tombstone可见性。共同前提是soft删除用PG `now()`写`deleted_at`，hard cutoff却用宿主机`Utc::now()+1秒`。实测：host请求前1796186006.810261、PG1796186008.421652、host请求后1796186007.060774；PG领先区间约1.361–1.611秒，中点1.486秒，超过原1秒预留。

按I2已允许的“构造方式”调整三处测试cutoff为专用PG `clock_timestamp()+1秒`。所有旧断言、批次数组、锁、超时及生产SQL保持。将这三处构造还原后，整个存储模块与R3逐字节相同；相关usage_cleanup/write/query/schema生产文件也保持原文。未修改Docker VM或系统时钟，未安装新PG。

构造调整后的定向验证88510：7通过/0失败，33.27秒，包括此前三个失败。重新冻结后34972完整默认通过1348/0/13（917.73秒）；70258完整无默认首轮结束1343/5/13，详情见下节。仍需无默认、时序、最终Clippy/fmt/负载quick及清理，不能据默认绿标记R4完成。

## 本地证据索引

- `/tmp/platform-refactor-r4-verification.json`：各批次结果、失败及日志哈希。
- `/tmp/platform-refactor-r4-final-source-hashes.json`：当前冻结源码；此前版本另存。
- `/tmp/platform-refactor-r4-final-static-audit-20261202/`：旧断言、字节oracle与依赖审核。
- `/tmp/platform-refactor-r4-o6-cpu-result.json`：CPU比较及范围限制。
- `/tmp/platform-refactor-r4-load-preflight/`：本轮专用容器/数据库/端口、仅本地mock的quick执行与清理脚本；尚未执行不记通过。

## 无默认首轮与完整重跑

无默认首轮1343/5/13（2678.17s），失败为nonstream发送前deadline、stream EOF idle、transient penalty外层超时、prompt injection 529和image响应超时。相同无默认二进制、源码冻结不变，五项串行复测5/0（226.91s），日志`/tmp/platform-refactor-r4-no-default-failed-five-recheck.log`。未将主机负载视为已证实根因，未改断言或超时。完整无默认矩阵第二轮session10939正在执行，日志`/tmp/platform-refactor-r4-no-default-recheck-full.log`；定点复测不代替完整门禁。只读诊断见`/tmp/platform-refactor-r4-no-default-failure-audit-20261202/README.md`。

## 恢复后的静态复核

`/tmp/platform-refactor-r4-final-static-refresh-20261202/`复核9个旧文件517个含断言函数、2758个断言宏无差异。含storage的31函数/219宏均相同；仅三处hard cutoff构造变化，规范回原表达式后整个storage mod与R3一致。account旧测试885413字节仍为当前文件完整前缀。全198份源码/清单hash不变，独立SSE oracle hash保持。

`/tmp/platform-refactor-r4-resume-stream-audit/README.md`复核9个生产Ok chunk出口与9个publish一一对应、guard每chunk一次take、early通道在tail guard外、EOF最终物理行span及多data/非法UTF8慢路；未发现具体可达新增缺陷。这是只读静态结论，不替代动态门禁。

完整无默认第二轮已出现`account_dispatch_uses_shared_request_deadline_before_pool_timeout`失败，尚待完整panic输出。其budget实际50ms，21相关函数及3完整文件与R3保持；预算前已acquire lease，但PG snapshot/selection未预热。只读分析见`/tmp/platform-refactor-r4-second-deadline-audit/README.md`，尚未确定失败断言或根因，不据此放宽门禁。

## 无默认第二轮结果

10939完整无默认结束1347/1/13（1520.79s）。唯一失败`account_dispatch_uses_shared_request_deadline_before_pool_timeout`在error type断言：实际`account_wait_timeout`，期望`account_deadline_exceeded`；outer2s与elapsed<1s均已通过。相关生产函数与R3一致。当前capacity helper用自wait_started累计耗时比较每次按绝对deadline重算的剩余max_wait，可能提前走wait_timeout；本轮不改变该生产语义。相同冻结binary定点复测1/0（6.75s，`/tmp/platform-refactor-r4-shared-deadline-recheck.log`），不代替完整门禁。随后串行执行时序85474，仍需无默认完整全绿。

## 最终时序与Clippy

时序85474：8/0（79.34s），`/tmp/platform-refactor-r4-timing-final.log`。包含三处storage fixture调整的最终Clippy22946：586≤598、136 buckets、57.06s，`/tmp/platform-refactor-r4-clippy-clock-final.log`，基线已按实际告警更新。源码不变，90152直接用冻结无默认binary运行完整第三轮，`/tmp/platform-refactor-r4-no-default-third-full.log`；没有新增Cargo构建或并发负载。

## 非流式测试夹具预热

第三轮90152在nonstream deadline再次FAILED后精确SIGINT停止测试PID6006，exit130，日志`/tmp/platform-refactor-r4-no-default-third-full.log`保留；无完整test result，不算完成矩阵，尚未输出该次panic正文。原冻结binary定点复测1/0（6.08s），`/tmp/platform-refactor-r4-nonstream-third-failure-recheck.log`。

停止重复完整重试，按I2允许的构造方式，在nonstream测试原route/budget构造前加载真实PG权威snapshot及同模型Redis selection runtime。无send/acquire/attempt reserve，不手写缓存；所有原断言、300ms dispatch deadline、1200ms上游响应延迟和8s外层超时保持。生产代码未改。此前失败已证明存在预算内冷准入，但第三次具体原因未获panic，不能声称预热已证实解决其根因。原account/tests旧字节前缀不再直接成立，后续审计以去除此一setup插入后保持为准。新冻结hash`/tmp/platform-refactor-r4-prewarm-source-hashes.json`；旧源码及所有原矩阵作为历史证据保留。31695默认单项必要编译验证中，随后需重新完整双矩阵。

预热单项31695通过1/0（6.54s，必要编译2m50s）。只读审核`/tmp/platform-refactor-r4-prewarm-fixture-audit/README.md`确认模型键/池ID匹配、无send/acquire/reserve/随机选号；预热可初始化epoch与清理过期租约，未声称零副作用。移除新增10行后原R3前缀与原目标函数逐字节相同，所有旧assert及300ms/1200ms/8s/10s保持。48535正在新默认binary完整矩阵。

预热后默认完整48535通过1348/0/13（1314.43s），`/tmp/platform-refactor-r4-default-prewarm-full.log`，源码冻结hash不变。66851串行无默认完整矩阵启动，含此次fixture修改必要编译，`/tmp/platform-refactor-r4-no-default-prewarm-full.log`。

预热后无默认完整66851通过1348/0/13（1184.50s），`/tmp/platform-refactor-r4-no-default-prewarm-full.log`；默认/无默认最终源码一致，双矩阵均绿。10226串行最终fmt/时序进行中。

最终预热后fmt通过。时序10226首轮7/1（73.89s），恢复池末轮0/256；同binary未改源码完整8项复测86814通过8/0（70.57s）。两日志`/tmp/platform-refactor-r4-prewarm-timing{,-recheck}.log`均保留。R3已有同类恢复流量失败历史，不能据此确定本次根因。99467最终Clippy/fmt串行复查中。

## O6完整quick与资源补证

普通debug服务48348构建完成（2m03s），冻结binary SHA256 `b09e93c5b6ca3bf7f1b84585b89c4a205e924499abad6c3d331e9b4f74968f81`。quick3727退出0，16scheduler+5overload全部PASS，严格提取`/tmp/platform-refactor-r4-load-redacted-evidence/quick-evidence.json`确认21报告及阶段、CPU/资源字段完整。独立cleanup0：端口无残留、新DB不存在、Redis13空、矩阵DB保留、binary前后hash相同。

异构资源硬判PASS：RSS36.9/69.3/27.5MiB、FD82/107/66，other24保持。overload部分末FD384/196/380需补证：其processSample未传端口，全部TCP误归db；末采样在client Agent.destroy前，仅停流后3s，不代表真实DB连接或客户端退出后settle。已有quick判定保留通过，但R4提交前补一个精确端口分类、客户端退出后持续观察实验，不能用分类解释冒充已实测回收。

资源补证45033采样完整。期间临时sampler短行计数问题修正后，从18份保留raw lsof重算12份派生JSON，备份原JSON并核验raw hash不变。采样后shell解析错误（运行中脚本有改动），trap仍返回0；该exit0不用于验收。独立执行report副本overload判定1/1 PASS、资源判定PASS、cleanup复查0。before35FD/other24；退出后0/10/30/100s为78/78/78/57FD，下游始终1，other24；usage backlog1207/503/0/0，100s RSS31.2MiB，上游19、PG9、Redis4。单burst/100s不替代长soak。

所有动态验证停止后，专用测试库124个符合`claude_pool_test_[0-9a-f]{32}`的残留schema清理，remaining0；专用Redis0 FLUSHDB后keys0。负载DB/Redis13/端口清理复查通过，专用容器保留。最终脱敏摘要/哈希在`r4-evidence-20261202/`，原始credentials/config/log未提交。
