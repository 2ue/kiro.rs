# G5实施检查点

基线G4 `b8446807`。最终54文件补丁、SQL标识符边界修复、单体overview平台分流和三项真实PG交错测试顺序无冲突合入，候选来源与SHA仍保留在worktree的 `target/platform-refactor-validation/g5`。

首次测试编译发现capture缺Value导入与overview错误返回泛型无法推断，修正后第二次发现测试Config结构更新碰私有config_path，改为从Default显式修改公开postgres字段。第三次测试编译通过（17m24s），机器load曾超过200，未据此排除失败。

冻结测试binary SHA `e35c55483662c61851440a7cdd24d633945994e28376e8d7380813c47f93e279`：g5_31/31、平台统计11/11、PG/Redis清理8/8、scope/审计两项和8项旧None路径全部通过。三PG交错实际证明exporter取消释放/gate恢复/pool1后续写入、Overview共享快照、checked水位在exclusive guard等待后重验coverage。测试结束专属g5_boundary backend为0。

Clippy首次582高于当前573，R0上限仍598，但文件基线不满足，未更新基线；继续修新增告警。后续lint清理与HTTP问题修正若改变源码，最终验证必须据实补跑，不拿上述binary假作最终。生产check/build与真实HTTP尚待完成。

UI合同审阅修正隐藏模型保存listed=false、cleanup显示持久任务scope，并补byPlatform/coverage类型和精确409提示；Node219/219与tsc+Vite通过。UI单独G6提交，不能代替真实HTTP。

全部新脚本与候选在独立worktree的target目录，不从/tmp启动。真实G3账号/官方目录与实际发布仍单列待验。

## 最终静态门禁与HTTP续接

Clippy新增分桶逐项清理后549≤573通过，基线未改；无默认生产check与默认build通过。冻结候选SHA `3101b9521eef0c3de6841bd4cfed272268ae38aff2e419bfdc045906f76a9c19`。

首轮HTTP `7a8ad9fe2b38` 已完成的全部功能断言通过，但工具清理将SCAN返回的bytes键转成Python repr字符串，导致UNLINK未删目标键。停服后精确删除5个本轮遗留键并核空；没有因此修改业务源码。工具修复RESP并明确最终namespace必须由停服后的lifecycle硬校验，不能用runner exit0冒称全部清理完成。

首轮AccountRisk是空统计，不能替代非空SQL解码验证。其fixture缺少routeKind/accountBilling，与时间窗口无关；补足真实synthetic账号ID、account路由事实和raw/reported billing对象，严格None4/Some2。随后第二轮 `d4ea6089a29c` 在工具解析PG时间短时区`+00`时失败，改为PG JSON RFC3339时间，Python3.9纯自检通过。

第三轮 `f3f2ae6422f2` 与同binary第四轮 `19541ede3f81` 都在 `GET /usage-dashboard?timezone=UTC&platform=gemini` 超过原20秒socket deadline。已完成检查104/104、103/103通过，records精确None4/Some2通过；非空Risk尚未触及。两轮fixture、停服后namespace、schema、业务Redis清理全部通过，候选未变，无监听残留。保留两次失败，未放宽deadline或将其统一归因机器load。

只读定位发现Dashboard逐窗口coverage预检反复开启事务并导入同一个export snapshot，形成查询放大。新修复仅在本次不可变snapshot内缓存一次coverage并由clone共享；普通实时scope不缓存，实际数据读事务内coverage读取及边界重验完全保留。新增真实PG测试定义覆盖256次clone读取不新增coverage SELECT、query事务仍重验、live generation变化及pool1/2/3完整Dashboard双平台非空计数/原20秒deadline。当前统一测试编译进行中，不能将静态修复称为动态通过。

G6浏览器发现清理方式卡片继承通用Button固定高度与不换行导致文字重叠，修为纵向、自适应高度和正常换行；Node219/219与重建通过。隐藏模型保存listed=false及清理任务实际scope已实际操作；最终布局和history-gap浏览器复核受Chrome DevTools超时影响仍待补证，不能以此前截图替代。

## Dashboard修复动态结果

最终测试编译通过，冻结test binary SHA `84e83c17078ad159b45b2474276e4e8f2ddc7d297a962348a52f9173e31bdc50`。g5_33/33通过（166.07s），包含pool1/2/3完整双平台非空Dashboard原20秒与快照coverage复用/事务内重验。平台统计组首次10/1，失败为并发Summary等待snapshot gate5秒后busy；同binary定点1/1通过，整组复核11/11（88.61s）。首次失败保留，不归因单一机器load。清理8/8、golden两项覆盖48用例通过；Clippy549≤573、无默认生产check与默认build通过，基线未改。

新候选SHA `e722705551f4de1a8930735aed61ca7481afd6d7c6764ec1cb1e1f8d40ae2981`。HTTP `e25c8adc9cda` 完整254检查零失败，AccountRisk None4/Claude2/Gemini2且raw/reported计数一致，全部目标夹具时间处于窗口内；fixture清理、停服后namespace/schema/业务Redis全部通过，候选不变。既有两次同请求20秒失败均保留；新候选通过原期限，没有延长或跳过接口。

worker进程重启专项首次在启动前端口预检OSError；第二次真实暂停后工具要求不存在的remainingRows/remaining_rows字段，暴露静态候选oracle假设。后端HTTP确有processedRows1/batches1/platformGemini，余量应通过独立PG COUNT验证。工具正按真实DTO修正后继续，未给产品加字段迁就工具。

G6最后通过独立无界面官方Chrome/Playwright完成三项补证并目视检查，截图、219测试与生产构建见[G6验收](g6-verification-20261205.md)。无界面进程与mock已结束，旧DevTools失败保留。
