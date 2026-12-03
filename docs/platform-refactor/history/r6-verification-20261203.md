# R6 数据层平台字段验收

2026-12-03，独立worktree `2ue_kiro.rs-platform-refactor`，分支 `feat/platform-refactor`，基于R5 `c0f1d437`。代码门禁、完整R5旧结构＋合成数据的真实PG正式迁移及配置包实际HTTP往返均通过，R6完成。副本口径按当日“不能mock么”的明确意见调整；原索要生产副本的阻塞历史保留于检查点。未推送、未发布、未接触main或现网。Goal工具保留旧blocked且无恢复接口，实际执行已恢复，完整目标不改。

账号与用量记录新增common Platform，旧JSON缺省Claude；请求平台来自ctx或挂载adapter。数据库账号/资格/usage读取严格使用SQL平台列，创建/复制/导入固定Claude，更新不开放改平台；Create/Update管理请求继续忽略该字段。配置包仍formatVersion1，缺失平台与当前Claude包比较无差异，显式未知平台包被拒绝。

追加版本迁移先增加两表平台列与账号CHECK，再按既有机制处理平台时间索引。旧8份版本SQL不改。历史JSON不重写、新平台汇总不回填；更新/清理/维护通过原字段存在性保留已物化维度来源，防止旧记录扣掉新平台桶。原全局、路由等汇总算法与查询保持。

| 门禁 | 真实结果 |
|---|---|
| 平台定向集合 | 191 passed / 0 failed，107.69s，编译2m01s |
| 默认完整矩阵 | 1365 passed / 0 failed / 13 ignored，634.88s |
| 无默认完整矩阵 | 1365 passed / 0 failed / 13 ignored，753.80s，编译2m17s |
| 时序完整集合 | 8 passed / 0 failed，70.39s |
| Clippy，Rust1.92 | 553 ≤ R0 598，159buckets，51.90s |
| UI | 179 passed / 0 failed，Vite构建3.81s |
| 格式、diff、链接 | cargo fmt/diff通过，189本地链接0失效 |
| 完整旧结构本地副本 | R5完整18表＋合成数据；候选正式maintenance migrate两次通过，2.956s/1.701s；17业务表摘要保持，完整幂等 |
| 配置包真实HTTP往返 | 10项检查通过；完整/缺platform包apply后严格比较无差异；非法platform及脱敏apply拒绝 |

两个新增真实PG用例在定向及双矩阵均通过：重复迁移、平台列/约束/索引、账号与usage行数及历史JSON保持，混合旧新记录update/reset/rebuild/backfill/软硬清理时的平台桶数量正确。其来源是专用随机测试schema，覆盖结构回归；不能据此宣称实际现网结构副本验收或大表锁耗时通过。

静态审计：245冻结文件无漂移；20Rust增量文件中559旧测试、3218旧断言均保留顺序与属性，另增1平台断言；9新增测试。48golden、4快照、2脚本54资产原字节。11完整Account/Eligibility/UsageRecord构造都含平台，7PG读取、6历史来源传递、维护迁移顺序已核。依赖检查仍24旧桥，R8/R9收口，无新增反向边。

日志与运行索引：`/tmp/platform-refactor-r6-verification.json`；冻结`/tmp/platform-refactor-r6-s1-source-hashes.json`。小型脱敏证据见[r6-evidence-20261203](r6-evidence-20261203/checkpoint-hashes.json)，实施细节见[检查点](r6-implementation-checkpoints-20261203.md)。245项源码冻结继续零漂移；本轮仅补一次jobs1普通binary构建（4m21s），供正式迁移与HTTP复用，没有重复双矩阵。

## 完整旧结构与实际执行

来源为R5 `c0f1d437` 的完整SCHEMA_SQL、20个旧机制索引及schema自带索引；旧8份版本SQL原字节hash全部保持，按默认启动真实可达路径恢复6个旧marker，并未伪造互斥的维护marker。18张表全部含合成夹具：6账号、12usage、旧汇总、配置、目录、审计、清理任务/水位等。独立数据库只在专用PG容器内创建，不来源于生产导出。[来源manifest](r6-evidence-20261203/full-copy-source-manifest.json)。

冻结候选SHA256 `41c558467c644ba06f79fa917fbfd2799d096202afc64032a59655e284801ac0`。两次正式 `maintenance migrate` 均exit0；17业务表的行数及原字段摘要不变，sequence不变，旧版本marker的checksum与applied_at不变；仅更新inline-schema并增加platform migration marker、两列及索引。两轮独立capture/compare通过，after1与after2完整快照同SHA，幂等包括marker时间。历史JSON字段missing8/present4/null1保持；platform桶0→0，没有回填。额外 `maintenance usage-indexes` 成功恢复删掉的新索引，整个快照仍与after2相同；此为小表startup-safe分支，不声称实测大表concurrent分支。[独立复核](r6-evidence-20261203/full-copy-independent-review.json)。

耗时2.956s/1.701s；锁采样观察到AccessExclusiveLock，未授予计数均0。采样受客户端调用间隔影响，只能说明本轮小型合成夹具的观察，不证明生产规模、锁上限或无瞬时等待。[首轮锁采样](r6-evidence-20261203/full-copy-maintenance-1-timing-locks.json)。

## 配置包往返与首轮夹具修正

另建完整R5结构数据库，种2禁用账号、场景/模型/价格/请求密钥五集合及2旧JSONusage，再正式迁移，候选HTTP仅绑定127.0.0.1:39186。外部价格同步经拒绝连接的本地代理稳定失败后才运行API脚本；未向上游推理。首轮实际apply虽200且changes为空，独立严格比较发现SQL手写夹具缺少旧程序正常保存会写入的9个override null字段与各路由6个嵌套默认字段；没有放宽比较或改业务源码。R5与R6的相关类型/重映射/旧事务规范化源码相同，[源码对照](r6-evidence-20261203/http-fixture-normalization-proof.json)。保留[首轮失败](r6-evidence-20261203/http-initial-failed.json)，将数据按原真实apply规范化后清本轮临时账号，重新开始严格验证。

[最终10项通过](r6-evidence-20261203/http-normalized-passed.json)：Create/Update忽略外部platform；完整包与缺platform旧包均dry-run→实际apply→再导出，自身compare及独立JSON比较一致；formatVersion仍1，平台Claude；未知字符串/null/对象平台apply400且随后导出不变；脱敏包可预览不可apply；最后删除临时账号后原包保持。比较只忽略exportedAt和顶层集合顺序，保留ID与全部业务字段。两条历史usage的JSON摘要在HTTP全程保持，平台SQL列均Claude。

两个本轮数据库已drop，HTTP进程96670已停、端口无监听，本轮Redis唯一namespace的1个key已移除；专用PG/Redis保留供R7，不清共享target或其它服务。[清理证据](r6-evidence-20261203/cleanup.json)。完整小型报告/hash随提交，原始含合成密钥API包仅留本轮/tmp0600文件，不入仓库。

副本执行准备：[只读数据/schema对照工具](../validation/README.md)已通过50项模拟检查与专用PG合成正反例，能识别内容变更、缺索引、重复报告和覆盖；临时schema已清理。它不执行迁移、不存明文，工具可用不代表真实副本验收；初两版连接缺陷及修正保留于实施检查点。
