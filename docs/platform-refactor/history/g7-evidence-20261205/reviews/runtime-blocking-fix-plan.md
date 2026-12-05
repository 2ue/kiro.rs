# RuntimeConfigStore worker 阻塞最小修复

2026-12-05 已按主线确认方向实施，产品改动仅 `src/config/runtime.rs`；尚未运行Cargo或测试，供主线统一最小编译/回归。

## 最终实现

- public同步update/reload进入 `run_config_mutation`：MultiThread在取mutation mutex之前调用block_in_place，覆盖等待锁、持久化、安装与通知的完整原序列；private inner保留旧语句顺序与错误传播。
- PG桥MultiThread捕获当前Handle并在已有blocking边界内Handle.block_on，复用调用者runtime；不再在单独2worker fallback runtime驱动共享主PG pool。
- 保存/读取原5秒timeout不变，mutation仍串行，持久化失败不install，通知顺序不变，不新增async接口、不修改调用点。
- 无runtime与current_thread原fallback分支保留，scope线程代码没有增加。current_thread依赖同一原runtime任务时存在旧同步限制；本修复不声称解决该模式。生产main明确为MultiThread，已知生产HTTP和Redis listener同处该runtime。

## 新增回归

测试模块仍在文件末尾，保留原3项断言。

1. `config::runtime::tests::concurrent_reload_does_not_block_runtime_while_update_waits_for_persistence`：单worker MultiThread，fake save取得mutation后由Semaphore保持等待；并发reload先通知entered再同步争锁；独立原runtime heartbeat执行yield与10ms timer后才释放save。要求1秒内完成、heartbeat执行时update/reload未完成、结果Updated→Reloaded顺序且最终快照正确。持久化内部spawn的小任务记录worker线程名，必须与调用runtime相同，排除被错误驱动到runtime-config-storage。该测试同时检验锁前blocking与复用原runtime，非镜像实现。
2. `...::synchronous_persistence_without_caller_runtime_preserves_roundtrip_and_failed_update`：无runtime sync保存/读回使用原owned fallback；保存故障必须快照Arc/generation保持且不发通知。
3. `...::current_thread_persistence_keeps_independent_future_fallback`：保留current_thread原独立future可用功能，确认spawn在runtime-config-storage；不声称可驱动依赖原current_thread的任务。

无真实PG、网络或服务，未为测试改Cargo features或依赖。Cargo.lock为Tokio1.48.0，未使用其unstable runtime::Id API。

## 静态检查与验收边界

Rust1.92 rustfmt格式化与--check通过；git diff --check通过。未Cargo/测试/服务，未修改正在运行full g所用binary或资源；产品与diff哈希见runtime-blocking-fix-freeze.json。

主线需对统一编译binary运行runtime6项（原3+新增3）、真实routes→runtime连续PUT与通知竞争、最终完整/时序及full内嵌B2。原d/g失败保持，只有新真实组合结果能关闭500门禁。
