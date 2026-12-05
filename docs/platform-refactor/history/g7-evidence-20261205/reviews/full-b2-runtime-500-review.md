# full 负载后 B2 runtime 配置 HTTP500 只读诊断

结论：**g轮失败是服务端5秒配置持久化future超时；同一窗口存在主Tokio runtime约5秒调度停顿，源码确认runtime mutation锁在普通Tokio worker上存在阻塞等待路径。** 这是服务内部同步路径的真实问题线索，不能用工具加timeout/重试或归为usage未排空解释。现有日志没有失败时PG wait_event/阻塞PID或线程栈，尚不能把“PostgreSQL锁自锁”写成已证唯一根因。

本轮只读已有运行日志与源码，不执行Cargo、客户端/服务、数据库查询或资源改动。写本报告和 [结构化证据](full-b2-runtime-500-review.json)，不修改产品。

## 两次真实失败的定位

- g `mixed_platform_isolation.json`：PUT routes 在06:04:28.513开始，16.10ms返回200；紧接PUT runtime在06:04:28.529开始，5013.76ms返回HTTP500。工具deadline为30000ms，失败原因不是客户端超时。
- g `server-matrix.log:18346` 同一请求窗口记录 `INSERT INTO runtime_config ... ON CONFLICT ... RETURNING version` 的SQLx慢语句，rows_affected=0/rows_returned=0、elapsed=5.0013445s；下一行RuntimeConfigStore桥接记录save耗时5007ms。
- d轮原失败保留工具TimeoutError，但其server.log:17641–17642也记录同一SQL4.9961775s、save5003ms；两轮都实际触达同一5秒服务边界。
- g恢复阶段PUT原runtime仅63.04ms成功，说明不是这份runtime payload必然无效或服务永久卡死；前一步routes保存也走同一个RuntimeConfigStore.update，不是只runtime PUT会触发的独立SQL。

`block_on_runtime_pgsql`（runtime.rs:192）对整个store.save包装硬5秒，失败随后map为InternalError，再由handlers返回500。失败先于`install`，所以该请求不会由正常安装路径发布自己的成功通知；不能以失败后出现的热加载通知推断500已经成功安装。

## 调度停顿与确定的同步等待链

g的usage-observations：06:04:02/12/22均writerAccepted=writerFinished=52344、writerQueueAvailable=4096（全空）、dispatch inflight/queued/pending release均0；06:04:22 runtimeLag4ms。失败窗口那次观测记 `runtimeLagMs=4992`，lastRedisRuntimeEventAtMs=1796450668538，即runtime PUT开始后9ms；writer和dispatch仍为空。之后lag回4ms。

runtimeLag由主runtime中20ms sleep的迟到程度产生（common/runtime_lag.rs），不是PG执行耗时字段。采样行at在HTTP取值前生成，不能把它当作停顿窗口中所有HTTP都正常响应。该观测证明主runtime任务有约5秒迟到，不能仅凭PG“slow statement”称数据库远端慢。

源码链：

1. routes PUT调用 `RuntimeConfigStore::update`；update在runtime.rs:95取得`parking_lot::Mutex` mutation，跨store.save与install保持序列化。
2. 成功routes安装的订阅者（app/stages.rs:439）`tokio::spawn`发布`admin_config_changed`；下一runtime PUT已经开始并取得mutation后，旧routes通知可在Redis listener被读取。
3. Redis listener（app/runtime_events.rs:87；定时分支:114亦同）在普通异步任务中直接调用同步 `reload_from_postgres`。
4. reload在runtime.rs:119先执行同步`mutation.lock()`；这次竞争发生在`block_on_runtime_pgsql`的`block_in_place`之前。因此等待mutation的worker不会被Tokio替换为可调度工作，而会被parking_lot直接停住，最长覆盖正在进行的save等待。
5. 持锁update在另一全局2线程`runtime-config-storage` runtime上poll共享main创建的PG pool。跨runtime本身不等于必然非法，但其I/O资源与pool后台回收仍可能依赖原runtime的进展。原worker被同步锁停住时，这种分离放大依赖反馈风险。

当前listeners只失效状态、spawn发布或替换API key，没有同步重新调用update/reload；因此没有源码依据称“install监听器直接递归重入mutation锁”。实际风险位置是**并发Redis reload/periodic reload等待另一个update持有的同步锁**，不是已安装回调递归。

## PG日志能证明与不能证明的内容

本机锁定SQLx0.8.6源码的QueryLogger在 `PgConnection::run` 开头创建，已经取得pool connection，随后才wait_until_ready、prepare、写socket和接收server响应。因此5秒慢语句不支持“主要是pool acquire排队”的断言，也不等同数据库已执行5秒或被某事务锁住。取消时rows0不能证明SQL绝未提交；需要持久配置版本或后端状态辨别commit-unknown。

save本身是一条隐式事务UPSERT，没有显式事务/锁后再回调应用代码；相邻routes save已返回、SQLx fetch_optional会消费至ReadyForQuery，未见它自行持有default行锁的必然路径。coordinator写的是不同runtime_config id，usage用独立pool且已排空。以上排除具体无证推断，不排除其它backend锁、I/O或驱动进度问题；日志缺PG现场等待对象和线程栈，不能确认唯一底层阻塞者。

## 最小可证修复方向与复测

先修已确认会阻塞Tokio worker的mutation等待：把完整同步update/reload事务包在调用方合适的blocking边界内（MultiThread使用block_in_place，或异步调用处spawn_blocking），边界应在`mutation.lock()`之前，覆盖routes PUT、runtime PUT、Redis事件/定时reload，不能只包内部store.save。保持现有串行更新、持久化失败不安装、监听顺序和5秒持久化deadline。

同时使MultiThread场景在`block_in_place`中用已捕获的原`Handle::block_on`轮询PG future，沿用当前`block_on_admin_store`同runtime模式；独立fallback runtime只服务没有可用调用runtime的同步上下文。该项移除跨runtime驱动依赖，但仍需回归验证，不能从源码改动直接称本轮500已修。

有意义的最小回归：以barrier让第一次save持有mutation，令同一原runtime任务驱动save完成，同时启动Redis式reload竞争mutation；独立计时/probe任务必须继续运行、两次操作按序完成，持久化错误保持快照不变。它应能在小worker数稳定暴露普通worker同步阻塞，而不依赖外部PG或放宽时间阈值。随后用真实PG验证routes PUT紧接runtime PUT与并发通知，以及原full-after-load内嵌B2完整6阶段/原阈值/清理。若修后仍失败，下一轮需在5秒窗口捕获PG wait_event/blocking_pids或线程栈，补足唯一阻塞者证据。

本报告提出的改动尚未实施，没有增加timeout、重试、跳过B2或修改验收断言。当前g与d仍保持FAIL，独立c通过不外推full组合通过。
