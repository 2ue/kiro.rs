# Claude failover 首败诊断与最小修复

状态：2026-12-05 源码确认第一项为真实双扣时间缺陷，主线已授权在独立 worktree 作最小修复；未运行 Cargo、服务或修改旧断言。第二项保留 3 秒原限制继续诊断，不预先归类噪声。

## 修复前确认与实施方案

首败日志 `full-default-before-eof-fix.log:2316` 显示共享 deadline 测试实际得到 account_wait_timeout，期望 account_deadline_exceeded。capacity.rs 同一等待路径先以 `dispatch_deadline-now` 缩短 max_wait，再比较/减去 `started.elapsed()`，将时间重复扣除；Redis admission/renew 或多次提前唤醒会在真实 deadline 之前产生 account_wait_timeout。例：shared D=50ms，wait started=0，now=25ms，则 elapsed25>=remaining25，错误提前结束。影响不只标签：wait timeout retryable=true，deadline exceeded=false。

最小改动固定绝对 queue_deadline=wait_started_at+configured_wait，并与 shared dispatch_deadline 取 min；remaining 只计算 effective_deadline-now，expiration 分类由先到截止来源决定，相等时 shared 优先。普通 Wait 入场及 Redis admission/renew 后都使用该相同期限，保留无 shared 的队列等待原行为。CoordinatorUnavailable 分支也存在同样双扣，统一绝对 remaining，但维持原 coordinator 错误类型与 retryable 合同，不扩大错误语义。

新增纯时间边界测试覆盖多次早醒不提前超时、shared先到、queue先到、同刻与无shared；无需DB/sleep，原50ms真实集成测试不动。完成后仅执行 Rust1.92 rustfmt/check，主线最终binary运行两项精确回归。

## 已实施与检查边界

产品改动仅 `src/dispatch/capacity.rs`：新增私有 CapacityWaitDeadline 固定绝对截止与先到来源；普通 Wait 两次期限判定、队列 lease TTL 入参和 CoordinatorUnavailable 两次剩余时间计算均使用相同 deadline。普通 Wait 的 shared 先到或同刻为 `account_deadline_exceeded`、retryable=false，队列先到为 `account_wait_timeout`、retryable=true，原无 shared/legacy zero 配置默认60秒仍按固定队列等待期限。CoordinatorUnavailable 维持 `account_coordinator_unavailable`，只去除重复扣减。模型不可用/非 Wait 等即时返回分支没有改动。

新增同文件两个确定性单测，不访问DB或sleep：`dispatch::capacity::deadline_tests::repeated_early_wakeups_preserve_the_shared_deadline` 验证0/10/25/40/49ms早醒不会提前到期，50ms产生正确非重试错误；`dispatch::capacity::deadline_tests::capacity_timeout_classification_follows_the_first_deadline` 验证无shared、queue先到、shared先到、同刻及原timeout消息/retryable合同。原 failover 50ms 集成测试及旧 capacity 断言均未改。

Rust1.92 `rustfmt --edition 2024 src/dispatch/capacity.rs`、同版本 `rustfmt --check` 以及 `git diff --check -- src/dispatch/capacity.rs` 均exit0。本代理没有运行 Cargo或测试；新增测试通过情况和真实50ms最终结果待主线最终binary精确执行。

## 第二项 404 invalid-model 外层3秒Elapsed

首败日志仅显示测试 `src/dispatch/tests/failover.rs:532` 的外层3秒 timeout 到期，没有记录第一个/第二个 fake 的命中次数、阶段耗时或最后 future 所处位置。因此现有证据不能把它定性为404分类缺陷，也不能笼统归为资源噪声。

源码路径可核对：

- 测试创建独立PG schema、独立Redis UUID key prefix；两个本地HTTP fake立即返回JSON，每池并发4、全局8、最多跨池2次、same_pool_retry_count=0，因此没有配置的同池退避或有意3秒上游延迟。外层计时从调用forward开始，不包括创建fixture。
- `platform/claude/errors.rs:211` 将404+invalid-model归为retryable model_unavailable；`dispatch/retry_route.rs:68` 对该路由错误直接允许cross-pool（即使冷却禁用也匹配安全消息），默认status列表亦包含404。与模型不存在的本地precheck不同，两个pool均声明支持4-6，precheck通过，无法解释为“新adapter拒绝404后不换池”。
- ClaudeAdapter保持trait默认 `is_client_request_error=false`，G4新增通用health gate不会屏蔽Claude模型冷却或改变该cross_pool路径；`model_precheck_facts`提取对Claude保持旧条件。当前未提交的Gemini SSE/EOF/keepalive改动不进入该非流式HTTP错误路径。
- 前向过程有独立I/O上限，累计并不承诺小于测试3秒：cold authoritative snapshot wait=2.25秒、PG query=2秒；Redis epoch/快照/lease各至多2秒；每池dispatch fence shared wait=.6秒；模型冷却名单写入共享总期限=.5秒。真实延迟、调度饥饿、DB争用或协调恢复任一均需阶段证据，不能仅据这些上限推断本次发生。
- model_unavailable被 `should_record_account_soft_failure`排除，没有软失败写入退避；same_pool=0也跳过唯一显式retry sleep。模型冷却后excluded只排除主池，副池依旧可选。capacity双扣缺陷只有进入容量等待才触达；此测试预期两池均空闲，源码不足以证明两项是同一根因。

## 主线精确复测建议

复用最终编译的测试binary与隔离PG/Redis环境，先逐个按 `--exact --nocapture --test-threads=1` 跑原50ms shared deadline与原3秒404测试，记录binary SHA、退出码、耗时和完整输出；再跑 `dispatch::capacity::deadline_tests::` 两项及既有capacity无shared/expired-shared/coordinator等待回归。不能把单独pass写成原全套首败从未发生。

若原3秒404仍复现，保留原断言，通过一次临时诊断在timeout发生时记录两个fake命中数和阶段（snapshot→select→lease→fence→first HTTP→classification/cooldown→reselect→second HTTP）耗时：0/0优先看前置PG/Redis；1/0看错误处理/cooldown/第二次选择；1/1看第二次响应/输出路径。只为采样增加诊断，不先调宽timeout、不关闭真实DB/Redis，也不改cross_pool断言。本代理未加入这些额外诊断或执行测试。

## 与既有提交关系

`git blame`证实双扣片段来自 `c0f1d437`（R5调度拆分）已存在，非本轮Gemini EOF新改动；这仍是实际共享核心缺陷，应在当前目标修复。G4 `b8446807`仅对failover添加adapter能力/precheck/health判定，没有改capacity双扣公式；Claude默认行为保持。404测试与retry classifier在最近G4及本轮变更没有相关内容差异，动态复测仍为最终判据。

## 冻结前零值与入队边界复核

`AccountsConfig::effective_dispatch_max_wait_secs`（accounts.rs:430）对 raw=0 返回 defaults.rs:288 的60秒，对 raw>0返回自身，因此产品调用的 configured_wait 恒正，旧 max_wait.is_zero 只可能来自 shared deadline到期，不存在“无shared且真实configured=0”的错误类型兼容差异；不额外改变helper的不可达输入合同。

Redis admission本身不识别dispatch deadline；`account_queue_lease_policy(Some(Duration::ZERO))`仍给60秒安全TTL并尝试入队。为避免新入参在expiration检测之后重新采样now恰好跨deadline变0，普通Wait入口改为同一次now同时计算remaining与expiration，判未到期后的正remaining作为lease TTL预算传入。admission/renew完成后仍重新按同一个绝对deadline分类；满队列/Redis错误保留原即时错误优先顺序，不在本补丁改变已有并发结果语义。

此微调再次通过Rust1.92 rustfmt/check与git diff --check；最终源码hash以manifest为准。
