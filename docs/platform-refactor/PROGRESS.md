# 实施进度

分支 `feat/platform-refactor`，worktree `../2ue_kiro.rs-platform-refactor`，从 `claude-main@4865c657`（1.0.21）切出。实现文档行号以 `6ed4599d`（1.0.19）为准；两者之间只改了 `admin/service.rs`、新增 `admin/usage_identity.rs` 与前端，`account/`、`anthropic/`、`model/`、`storage/`、`main.rs` 行号不变。

## 当前步骤

R1 骨架与无依赖模块搬移

## 步骤状态

| 步骤 | 状态 | 提交 |
|---|---|---|
| R0 准备 | 完成 | 见 git log |
| R1 骨架与无依赖模块搬移 | 未开始 | |
| R2 模型、计费与平台骨架 | 未开始 | |
| R3 usage 整形独立 | 未开始 | |
| R4 Claude 适配器（响应侧） | 未开始 | |
| R5 Claude 适配器（请求侧）与入口层 | 未开始 | |
| R6 数据层加平台 | 未开始 | |
| R7 调度按平台 | 未开始 | |
| R8 收尾 | 未开始 | |
| R9 检查强制化与文档 | 未开始 | |
| G1–G7 | 未开始 | |

## R0 清单

- [x] `scripts/ci/check-module-deps.mjs`（报告模式）：基线 29 条违规
- [x] `scripts/ci/check-protocol-literals.mjs`（报告模式）：基线 10 条违规
- [x] SSE 处理链对照：`account/tests.rs` 的 `legacy_sse_chain`、`current_sse_chain`、`refactor_sse_chain_matches_legacy_byte_for_byte`（6 组事件流 × 投影 / 历史清洗 / 返回请求模型三个开关；已用故意注入的差异验证能报错）
- [x] `Config::default()` 序列化快照：`refactor_snapshots::config_default_serialization_snapshot`
- [x] 路由行为快照：`anthropic::router::tests::refactor_snapshot_route_behavior`（6 个前缀含未定义的 `/dfcache/missing` × 5 个路径）
- [x] 整形参数快照：`anthropic::handlers::tests::refactor_snapshot_shaping_parameters_per_route`（5 条路由 × 流式 / 非流式）
- [x] 快照文件：`tests/refactor_snapshots/{config_default,route_behavior,shaping_parameters}.json`；`REFACTOR_SNAPSHOT_UPDATE=1` 才重写
- [x] clippy（1.92.0）N0 = **598**（基线文件允许 625）
- [x] `docs/platform-refactor/baseline/` 两个脚本的当前输出

## 测试环境

- 编译目录：共享 `/tmp/kiro-rs-rust-analyzer-target`（`.cargo/config.toml`）。
- 存储测试：一次性容器 `platform-refactor-test-pg`（127.0.0.1:35432，`claude_pool/claude_pool_test`）与 `platform-refactor-test-redis`（127.0.0.1:36379）。不使用 `kiro-rs-*-local`（其 16 个 Redis 库都有数据）。每次全量测试后 drop 全部 `claude_pool_test_*` schema 并 `FLUSHALL`；全部完成后删除这两个容器。

## 发现的问题

| # | 问题 | 结论 |
|---|---|---|
| 1 | 全量测试在机器负载 60–150 时，`account_non_stream_response_after_dispatch_deadline_is_not_cut_off`（默认特性与无默认特性都失败）与 `account_static_eligibility_ttl_recovers_cross_instance_changes_for_three_rounds`（仅默认特性失败）失败；单独运行 3/3 通过 | 已有问题，与本次改动无关（R0 只改测试代码）。根因：前者给调度截止时间设 300ms，从请求开始计时，账号选择（PG 快照与 Redis lease）也算在内；高负载下选择本身超过 300ms，截止时间在发送前就触发（`account/mod.rs:6925`）。后者断言快照 TTL 过期的时间窗口。不在本次范围修复；每步完成时这两条若失败，需单跑 3 次全部通过才算通过 |
