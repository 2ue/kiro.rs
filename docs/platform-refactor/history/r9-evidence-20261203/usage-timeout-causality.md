# R9 usage批写timeout与源码变化关联审计

结论：**没有找到R9在usage writer、热插入SQL、连接池或配置持久化中引入的具体回归机制；SQL资源外置没有改变热插入文本/次数、锁顺序或启动DDL内容。timeout根因仍未证实。** 这是源码差异和既有日志的限定结论，不证明R9所有间接性能影响为零，不因R4/R7也掉落就归因环境。只读源码与既有证据，无HTTP/SQL/DB/Docker/Cargo/测试/服务操作，无生产编辑。

## R8→当前的精确比较

基线R8 `7f7a712d`，当前S3 260源码/SQL最终零漂移。18个完整文件逐字节相同：usage/mod、recorder、record、ports、key_limits，storage/usage_ports，PG usage_write/usage_query/config/accounts，config infra/defaults/mod/runtime，app startup/shutdown，以及原load runner/lifecycle。另6项caller/依赖检查同：dispatch/record、gateway/rejection、storage/account_events、app/shutdown、Cargo.toml和Cargo.lock（shutdown与前集重复，不能把24称24唯一文件）。

PG mod仅RawUsageSource改指同一contracts类型；还原此导入后整个文件逐字同。app/stages仅key_limits旧三行重导出桥改为实际usage路径；还原该路径后整个stages逐字同。没有修改连接池初始化、主/usage池分离、配置加载保存、writer注入、后台retention或关闭顺序。

11个连接/guard/insert相关body直接逐字相同，包括production_pool_options/outside_transaction/connect/connect_usage、shared cleanup guard、record-ID guard、record_batch与upsert。SQLx等依赖锁定完全相同。完整hash见source-comparison.json及additional-callers-dependencies.json。

## SQL资源化是否影响热插入/锁/DDL

SCHEMA_SQL 26749B、SHA `a7cf8180d0f6ed2c0162ff6745cae0055ea02bb531af09ff00bda7a0145164a8`，资源与R8 raw逐字相同；将include_str展开回原literal后，**整个schema.rs逐字相同**。include_str在编译时嵌入str，不新增运行时文件读取、SQL执行或查询计划。其checksum、DDL、versioned SQL、migration/index/backfill顺序均不变。

九cleanup完整任务SQL逐字相同，改变的是create/latest/get/recoverable/claim/progress/renew/cancel/requeue任务元数据查询的资源位置与行解码；不是usage_records INSERT、rollup UPDATE、writer shared advisory lock或每record lock查询。原cleanup批删/水位/锁算法保持。FromRow新增只用于cleanup任务行，不在每条usage写入路径。

启动阶段仍主pool connect先完成migration/verify，再构建usage独立pool（verify-only），之后创建writer，最后HTTP服务对外。quick日志DDL notices集中07:21:32–33，HTTP启动07:21:34；首个已保最终timeout07:24:55。没有R9引入每批DDL、migration轮询或配置保存重试的调用。原runner不触发cleanup任务API或maintenance migrate，普通retention算法源码亦保持；但没有当时锁采样，不能声称不存在任何原有后台竞争。

## platform成本来自R6

R6 `3df1cdca` 已加入usage_records.platform列、账号platform约束、platform+created_at索引、UsageRecord serde默认平台、INSERT第30参数及冲突更新、旧行SELECT platform，并新增platform汇总维度（totals/time buckets）。这些可能增加每批写工作量，但 **usage_write.rs、usage/record.rs以及展开后的schema.rs均R6==R8==当前**，并非R9新增。旧JSON物化维度存在性用于防旧记录负扣新platform桶，来源也在R6。R5→R6原diff随报告保留，不把它误称R9性能优化或新回归。

## 当前批写的真实边界

writer单task，队列4096、batch最多64、coalesce25ms、每attempt整record_batch上限5s、最多3attempt、100/200ms退避。records.clone()先作为函数参数求值，随后5s包住返回future的poll/完成时间；clone本身不计入该timeout，future内含record去重/排序、pool begin/acquire、共享cleanup advisory guard、排序record guards、SELECT FOR UPDATE、逐条INSERT/ON CONFLICT、rollup聚合和串行upsert、COMMIT确认；不等价为单SQL statement_timeout。生产pool没有本轮新增acquire/statement/lock timeout；原idle-in-transaction60s与after_release探针保持。队列等待不在已出队batch这5s内，但单writer阻塞与重试会使队列填满并触发独立enqueue掉落。

record_batch完整事务原排序和锁顺序保持：记录id排序→shared cleanup锁→哈希record锁排序→旧行ORDER BY id/FOR UPDATE→逐条usage upsert→各rollup key排序逐组执行→COMMIT。未见R9新增反向锁顺序或N倍额外insert。主usage池默认6，quick日志确认6，主pool由原isolated config设置10；usage/dashboard共用这个独立usage池是原设计，六连接不等于六并行writer。

## 既有日志与late样本能证明什么

quick原server.log SHA `217c2e7c156954a64ee702f5a4adc2519ec575b2dfde5299073ce6db3fa31b78`。18个最终timeout放弃批次，record_count合计1133；原stats累计掉落59832还包含队列满等路径，不能把1133当总损失或把累计计数相加。

另有5条sqlx客户端慢语句：旧行SELECT1.016s、usage INSERT1.142s/1.386s、after_release `SELECT now() = statement_timestamp()`1.144s/1.226s。这说明日志观测到不止队列积压；但sqlx elapsed是客户端执行future墙钟，包含服务端等待、网络与客户端运行时调度，**不是PG服务器独立statement duration**，不能据此锁定DB/磁盘，也不能归因环境。成功慢批次日志1033条（仅阈值以上样本）max4986ms、样本p95 2844ms，不能当全部批次分布。无匹配deadlock/lock timeout/statement timeout/pool timeout/旧事务复用警告，仅表示未日志化，不能排除未观测等待或取消。

既有late observer只抓取一次原文件前缀，不调用端点，不审full进度：quick7样本最后07:56:08 writerAccepted−Finished3246、drop59832；defaults150样本最后08:09:00 backlog3671、drop3618。两mode是不同进程，不能相加；最后样本不保证恰在client退出或shutdown，不能补称已排空。after_finished包含成功或最终放弃，accepted==finished也只证明终结。

主原07:27:46单次PG13idle ClientRead/ready正常只代表该时刻，不能倒推07:24:55的timeout窗口无DB问题。timeout取消可能落在事务任何阶段，尤其COMMIT响应附近存在客户端超时而服务器结果不明；原upsert幂等与事务保护有处理，但缺服务器时序/记录id核验时，“dropped”应精确表述应用记为放弃，不能按日志单独证明每条在数据库物理上绝对缺失。

## 尚不能排除与下一最小证据

源码等同可排除R9资源外置改变热SQL/锁/池/持久化策略，不能排除上游响应/记录大小/到达节奏或新委托调用对运行时总工作量的间接影响。record caller与序列化类型保持、已有S3静态委托证据支持原语义，但本轮没有同输入R8/R9受控性能A/B，不能泛称零影响。

下一最小证据先定位一次5秒失败落点：同请求batch标识与backend PID，pool acquire/BEGIN、shared guard、record guard、旧行SELECT、逐条upsert、rollup、COMMIT的monotonic阶段时序，附pool size/idle/waiter。同步窗口的PG activity/locks/blocker/服务器duration才能区分客户端排队、运行时、网络与服务器锁/IO。若要判R9回归，再做独立授权的同冻结R8/R9 binary、同数据库初始态/输入profile/record负载的串行最小case；历史R4/R7掉落不是受控A/B。当前任务不加instrument、不运行实验、不改writer或timeout。

证据：source-comparison.json、R6原diff、quick-existing-log-evidence.json、existing-late-observation.json、summary.json。原late前缀副本含full行但本审仅汇总已完成quick/defaults，未轮询负载进展；原JSON/日志未修改。
