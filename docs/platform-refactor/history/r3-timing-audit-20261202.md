# R3 时序测试只读审核（2026-12-02）

本轮未发现 R3 改变质量采样配置、请求计时起点、质量评分或调度数据流的证据。两个失败的 L2 测试使用 `PassThrough` 账号，R3 新下沉的 Template、tracker 与数值投影不会被它们调用。已有源码与日志能够解释测试为什么依赖调度时序、采样收敛与请求重试，但不足以确定两次“恢复池 0/256”各自的实际根因。最终时序门禁仍未完成，不能用本审核或单测一次通过替代。

比较基线为本地 R2 提交 `9474a323b54c563ab22300d006801dc41d1a072c`，工作区为 `feat/platform-refactor`。本轮只做源码、既有日志和一次性测试容器的历史残留只读查询；没有启动 Cargo 或任何测试，没有修改源码或断言，没有修改、清理数据库与 Redis。收到禁止继续读取运行中服务的指令后，未再查询 schema 或 Redis。下列容器残留属于查询当时的历史证据，不代表随后运行的矩阵状态。

## 1. 既有运行结果

| 日志 | 结果 | 可直接确认的失败信息 |
|---|---|---|
| `/tmp/platform-refactor-r3-timing-final.log` | 7 通过、1 失败，62.69 秒 | 快慢分流测试：快池 54 次、慢池 202 次；恢复测试在本轮通过 |
| `/tmp/platform-refactor-r3-timing-isolated.log` | 快慢分流单项 1 通过，4.11 秒 | 单项通过没有记录当时的质量状态或分流数，不能反推上一轮失败原因 |
| `/tmp/platform-refactor-r3-timing-final-recheck.log` | 7 通过、1 失败，63.97 秒 | 恢复测试末轮：恢复池 0 次、健康池 256 次 |
| `/tmp/platform-refactor-r3-timing-clean-recheck.log` | 6 通过、2 失败，74.68 秒 | 恢复测试末轮仍为 0/256；PostgreSQL-only usage 测试在第 0 轮的 writer drain 断言失败 |

运行脚本 `scripts/ci/run-timing-sensitive-tests.mjs` 选择 8 个既有 `timing-sensitive` 测试，并使用 `--ignored --test-threads=1` 串行运行；每个 L2 测试内部仍启动 8 个 Tokio worker 和 256 个并发请求。外部机器负载是主代理另行观察到的背景信息，本报告没有将它单独认定为根因。

## 2. 可排除的 R3 行为变化

通过读取 `git show HEAD:<path>` 与当前文件，按函数定义的相同缩进结束位置提取后逐字比较，下列函数完整文本一致：

| 文件 | 与 R2 逐字一致的函数 |
|---|---|
| `src/account/mod.rs` | `record_external_success`、`record_pool_quality_sample`、`schedule_relative_quality_probation`、`select_account_candidate`、`account_quality_score`、`evaluate_account_degrade_relative`、`scan_pool_availability_from_filtered_pools_and_runtimes`、`forward_with_failover_result`、`forward_with_failover_inner`、`forward_prepared_once` |
| `src/account/tests.rs` | `test_account_manager`、`run_quality_wave`、`wait_for_quality_samples`、`l2_quality_config`、`l2_failing_pool_is_probationed_then_recovers_and_regains_traffic`、`l2_quality_shifts_traffic_to_the_faster_pool_within_one_priority_tier` |

以下文件相对 R2 没有 diff：`src/config/accounts.rs`、`src/config/defaults.rs`、`src/storage/redis/coordination.rs`、`src/storage/postgres/usage.rs`、`src/usage/mod.rs`。质量 Lua、质量参数默认值、usage writer 与其失败断言均不是本轮 R3 修改。

`record_external_success` 从独立的 `&AccountsConfig` 读取质量开关和采样参数；成功样本仍使用 `route.first_token_latency_ms` 与 `route.started_at.elapsed()`。`started_at`、`first_token_latency_ms`、请求预算和账号运行态没有迁入 shaping policy，仍是 `AccountRouteRequest` 自身字段。`test_route` 仍在原来的构造位置调用 `Instant::now()`，原 18 项整形表达式仅迁入 `Arc<ResolvedShapingPolicy>`。

只读 `Deref` 只返回 `&self.shaping`，不能覆盖请求实体字段或独立的 `AccountsConfig`；`DerefMut` 仅在 `cfg(test)` 下使用 `Arc::make_mut`。这两项失败测试未修改整形策略字段，不能由该兼容机制改变质量配置或计时起点。

L2 的 `create_messages_pool_with_concurrency` 使用 `create_pool_request`，后者明确设置 `usage_projection_mode = PassThrough`。当前 `account/usage_projection.rs::build_context` 首先检查该模式，随即返回 `None`，发生在模板缓存与模板构建之前；零用量修复也先按账号模式退出。历史残留数据库中的 `l2-flaky`、`l2-healthy` 两行同样确认是 `pass_through`。因此，新增的 `projection_template`、tracker 计算、shaping 成功提交与零用量数值算法不在这些 L2 请求的实际处理路径上。

## 3. 既有测试与生产机制中的可证实限制

### 3.1 三个样本不代表当前 wave 已收敛

`wait_for_quality_samples` 只检查每个账号的累计 `sample_count >= min_samples`，L2 将阈值设为 3。它没有记录 wave 前的计数，也没有等待本轮完成的成功、失败样本全部写入；前一轮已有 3 个样本时，这个等待可以立即返回。

`record_pool_quality_sample` 和 `schedule_relative_quality_probation` 共用一个容量为 32 的 semaphore，使用 `try_acquire_owned()`；拿不到许可就跳过样本或标记，不排队补发。后台 Redis 写入另有 500 毫秒超时。256 并发完成时，是否采到本轮的哪些样本由完成顺序和后台任务进度决定。上述机制与阈值检查均在 R2 已存在。

选择侧还有 100 毫秒的运行态快照缓存；质量写入不会在这里建立“本轮所有采样完成后再选择”的同步边界。检查单次实时 Redis 快照也不等于随后整轮选择均使用该状态。

### 3.2 快慢测试测量的是端到端耗时

慢 mock 在服务端增加 150 毫秒等待。质量成功样本的 `latency_ms` 却取请求创建后的端到端耗时，包含选池、Redis/lease、HTTP 调度和客户端处理；非流式请求未产生流式首字时，TTFT 为 `None`。因此 mock 的固定等待不能保证两个账号最终 EWMA 的大小顺序。

EWMA 默认 alpha 为 0.2，采样有容量与超时限制，测试又只等待累计 3 个样本。样本延迟、样本选择和运行态缓存可以使分流依据与 mock 的 150 毫秒差异不一致。第一轮实际出现 54/202、隔离单项随后通过，只能说明结果随运行条件变化；日志没有当轮每个账号的 EWMA、采样丢弃数和候选分数，不能断言实际是哪项延迟反转或丢样导致失败。

### 3.3 恢复测试没有在等待期间产生持续探测

恢复测试阶段三每 500 毫秒读取运行态，等待瞬态失败连击为 0、避让期结束。这段循环没有发送请求。测试注释中“等待约 30 秒里探测流量持续压低失败率 EWMA”的描述并不对应实际循环；只有前后的 wave 产生样本。

等待条件也没有要求失败预算已耗尽、失败率 EWMA 已回落、1 秒恢复爬坡已结束或累计成功样本达到某个数量。劣化窗口默认保留 120 秒、质量样本 TTL 默认 600 秒，单纯等待瞬态失败键的 30 秒 TTL 不会清空质量历史。

`FailFirst` mock 的前 64 次实际到达失败，之后才成功；测试直到末轮份额断言之后才检查累计失败次数为 64。如果前面实际打到该 mock 的请求不足 64，后续仍可能遇到真实失败。但已有日志没有每轮 hit/failure 数，不能确认失败运行中是否发生了这种情况。

### 3.4 retry_max_attempts=0 的注释与生产语义不符

`l2_quality_config` 注释称 `retry_max_attempts = 0` 关闭重试；生产 `forward_with_failover_inner` 实际将 0 解释为 `max_pool_attempts = None`，即不设置该项池尝试数量上限，仍受候选、截止时间和共享预算约束。`run_quality_wave` 给予 5 次共享预算，默认重试状态包含 502。

因此，一次请求可能先在 flaky 失败，再在 healthy 成功；`count_successes == 256` 不能证明 flaky 的失败预算已经耗尽。mock hit 统计也不严格等同第一次选池的请求份额。这是 R2 即存在的测试夹具假设差异，本轮没有调整配置或断言。

### 3.5 0/256 尚不能归为普通随机波动

选择器先按含瞬态失败连击惩罚的有效优先级做硬分层；层外探测只向当前仍处于 probation 的同基础优先级账号开放。缺少末轮的连击、probation、候选可用性、质量分数、实际预算与每轮失败数，不能知道恢复池当时是否进入最终候选或探测候选。

代码能够构成“仍有旧/新连击、但已退出 probation，于是失去层外探测资格”等路径，也能构成样本未收敛和恢复爬坡中的低份额；这些是待证假设。两份失败日志只输出最后 0/256，没有输出已收集的全部 `recovery_deltas` 或最终运行态，不能把任何一条路径写成已证实根因，也不能仅用未播种 `fastrand` 解释全部现象。

## 4. 已取历史残留证据及局限

只读查询对象仅为本轮一次性 `platform-refactor-test-pg` 与 `platform-refactor-test-redis`，不是其他本地或生产实例。

残留 schema `claude_pool_test_bacaca0040ca49bcadfdceed5811a3f9` 中账号 1 为 `l2-flaky`，账号 2 为 `l2-healthy`；两者 enabled=true、auto_disabled=false、priority=5、max_concurrent_requests=512、usage_projection_mode=pass_through。

该 schema 的历史质量表保存了两行早期快照：健康账号于 `2026-12-02 01:11:50.748854 UTC` 写入 sample_count=2、recent_error_rate=0、latency_ewma_ms=88.2；flaky 账号于 `01:11:50.756874 UTC` 写入 sample_count=1、recent_error_rate=0.2。审计表于 `01:11:51.224720 UTC` 保存一次 `relative_quality` probation 事件，level=1、untilMs=1796173913054、ttlSecs=600。它们能确认该次测试启动与初次降级，不能恢复末轮状态。质量历史本就每账号约 60 秒节流，缺少完整过程。

Redis 曾读到少数仍有效的测试质量键；其窗口开始时间约为 `01:14:58–01:15:09 UTC`，每组样本数为 512、72、309/203，无法与上面 `01:11:50 UTC` 的失败恢复测试关联。它们不是那次 0/256 的运行态证据，故不用于根因判断。后续读取时对应旧键已经没有返回；没有做删除或清理。

PostgreSQL writer 的失败仅能确认 `UsageRecorder::drain(5 秒)` 第 0 轮没有报告 PostgreSQL 队列排空。相关 writer 源码与测试没有 R3 diff；日志没有 writer 错误、队列状态、PG 延迟或调度等待分解，不能证明与质量测试共享一个根因。

## 5. 本审核的完成边界

本轮已完成 R3 差异排除和既有机制审核，没有得到能够确定两次恢复零份额原因的运行时证据。若后续需要定因，缺口是各 wave 的实际 hit/failure、采样前后计数与 EWMA、末轮候选/连击/probation/恢复进度，以及 writer drain 失败时的队列和错误状态；这些证据当前不在既有日志中。

没有为了通过门禁重置质量状态、清理运行中测试数据、放宽断言或修改 retry/采样参数。本报告不将单项重跑成功算作完整时序矩阵通过，验收状态继续由主代理据实维护。
