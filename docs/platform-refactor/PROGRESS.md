# 实施进度

分支 `feat/platform-refactor`，worktree `../2ue_kiro.rs-platform-refactor`，从 `claude-main@4865c657`（1.0.21）切出。实现文档行号以 `6ed4599d`（1.0.19）为准；两者之间只改了 `admin/service.rs`、新增 `admin/usage_identity.rs` 与前端，`account/`、`anthropic/`、`model/`、`storage/`、`main.rs` 行号不变。

## 当前步骤

R2 模型、计费与平台骨架

## 步骤状态

| 步骤 | 状态 | 提交 |
|---|---|---|
| R0 准备 | 完成 | 见 git log |
| R1 骨架与无依赖模块搬移 | 完成 | 见 git log |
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

## R1 清单

- [x] `model/config.rs` 拆分为 `config/{mod,infra,admission,accounts,cache_policy,reported_usage,model_mapping,route_features,defaults,legacy}.rs`（按 03 第 9 节；以段落为单位拆分、函数体不变；跨文件使用的私有条目提升为 `pub(crate)`）
- [x] `model/{routes,runtime,arg,prefix_tool_plus_policy,prompt_injection}` 搬到 `config/`（`prefix_tool_plus_policy.rs` 改名 `prefix_tool_plus.rs`）；`model/mod.rs` 保留过渡重导出，R8 删除
- [x] O12：`default_true` 只保留 `common::serde_defaults::default_true` 一份（原 7 处，含 `admin/types.rs` 的 `default_true_flag`）
- [x] 检查：编译（含测试、无默认特性）0 错误；告警数与改动前相同（209）；golden 48 例与三个重构快照（含 `Config::default()`）一致；`config::`、`model::` 下 105 个测试通过；fmt 通过
- [x] `main.rs` → `app/{mod,stages,cli,health,runtime_events,shutdown,startup}.rs`（O11）：`async_main` 按原顺序切成 `cli / storage / services / dispatch / router / serve` 六个阶段函数，函数体为原代码分段，阶段间以结构体传递原局部变量；`main.rs` 只剩模块声明、分配器与 `fn main`
  - 验证：启动冒烟对比拆分前（R0 提交）与拆分后二进制，`/healthz`、`/readyz` 结构、`/cc/v1/models`、`count_tokens`、无账号时 `messages` 的 529、管理接口 200、未鉴权 401、SIGTERM 优雅关闭（exit 0、关闭完成日志一行）完全一致，只有 `runtimeLagMs` 数值不同；`app::` 下生命周期测试通过
- [x] `storage/postgres.rs` → `storage/postgres/{mod,schema,config,accounts,catalog,audit,usage_write,usage_cleanup,usage_query}.rs`；`storage/redis_cache.rs` → `storage/redis/{mod,coordination,usage}.rs`（`storage::redis_cache` 过渡重导出，R8 删除）。按 03 第 10 节，以行区间拆分并做逐行覆盖校验，函数体不变
  - 验证：编译两个特性 0 错误、告警清单与改动前一致；接一次性 PG/Redis 运行 `storage::`、`migration::`、golden、三个快照共 90 个测试全部通过
- [x] `anthropic/usage.rs` → `usage/{mod,record,query,dashboard,recorder}.rs`（`anthropic::usage` 过渡重导出，R8 删除）；编译两特性 0 错误、告警清单不变；`usage::`、golden、快照 44 个测试通过
- [x] `accounts/{mod,requests,status}.rs`：账号枚举、`Account`、`AccountEligibility`、`AccountOverrides`、`validate_account_fields`、`mask_account_key`、header override 规范化与黑名单、管理端请求类型、状态与调度观测类型（`account` 下保留 `pub use crate::accounts::*` 过渡，R8 删除）；账号、管理、存储、迁移、golden、快照 158 个测试通过
- [x] 步骤完成检查：默认特性 1264 通过、无默认特性 1264 通过（各 12 个 ignored，接一次性 PG/Redis）；时序敏感 8 项通过；clippy 1.92.0 告警 598（= N0），基线按新文件路径重新生成；fmt 通过

## 暂停记录

- 2026-12-01 10:47：磁盘剩余 19G，暂停；13:16 用户清理后剩余 126G，继续。
- 2026-12-01 13:20 起：清理时 `~/.cargo/registry/cache` 被清空，首次编译需重新下载依赖（本项目 361 个 registry 依赖中缺 82 个），下载速度约 2 个/分钟；编译在后台等待下载完成，期间不做需要编译的工作。

## 并行工作

- Gemini 协议纯函数草稿：分支 `feat/gemini-protocol-draft`，worktree `../2ue_kiro.rs-gemini-draft`，目录 `src/gemini_draft/`（9 个文件，86 个单测通过，只在测试构建中编译）。已提交，G4 时迁入 `src/platform/gemini/` 并接入适配器 trait。

## 测试环境

- 编译目录：共享 `/tmp/kiro-rs-rust-analyzer-target`（`.cargo/config.toml`）。
- 存储测试：一次性容器 `platform-refactor-test-pg`（127.0.0.1:35432，`claude_pool/claude_pool_test`）与 `platform-refactor-test-redis`（127.0.0.1:36379）。不使用 `kiro-rs-*-local`（其 16 个 Redis 库都有数据）。每次全量测试后 drop 全部 `claude_pool_test_*` schema 并 `FLUSHALL`；全部完成后删除这两个容器。

## 发现的问题

| # | 问题 | 结论 |
|---|---|---|
| 4 | 第一次 R1 全量测试在负载 150–220 时，7 个账号调度用例失败（截止时间、同账号重试、换号、路由规则）；同负载下 R0 3 轮全过、R1 3 轮各失败 1–3 个；负载降到 90 后两边各 3 轮全过，负载 40 时 R1 全量 1264 全过 | 归为负载敏感（这些用例断言毫秒级时限）。R1 只改模块路径与可见性，没有改函数体；高负载下的差异可能来自拆分后单元编译布局不同带来的调度抖动。后续每步完成检查在负载 < 60 时运行全量测试，并在报告中记录负载 |
| 2 | **文档与代码冲突（待用户确认，R1 中未处理）**：02 章第 4 节规定 `config` 只能依赖 `common`，但 03 章第 9 节把 `RuntimeConfigStore` 放进 `config/runtime.rs`；它持有 `PostgresStore`（加载、保存运行配置），必然依赖 `storage`。`config/runtime.rs -> storage` 违反依赖规则 | 建议：`RuntimeConfigStore` 移到 `app/runtime_config.rs`（运行时装配，`app` 可依赖全部模块），`config` 只保留配置类型；需同步修改 02 第 3 节目录、03 第 9 节与第 11 节、04 第 1 节。等用户确认后执行，R1 其余部分照常推进 |
| 3 | 依赖检查新增 3 条：`config/routes.rs -> account`（`route_model_rule_allows`）、`config/admission.rs -> anthropic`（`KeyUsageLimit`）、`config/prompt_injection/mod.rs -> model`（测试代码里的旧路径） | 前两条是原有反向依赖，文档已安排在 R2（`route_model_rule_allows` → `models::support`）与 R5（`KeyUsageLimit` 随 `request_key_limits` → `gateway`，届时 `KeyUsageLimit` 类型需留在 `config/admission.rs`）处理；第三条在 R8 删除过渡重导出时一并改为新路径。R9 强制模式前必须清零 |

| # | 问题 | 结论 |
|---|---|---|
| 1 | 全量测试在机器负载 60–150 时，`account_non_stream_response_after_dispatch_deadline_is_not_cut_off`（默认特性与无默认特性都失败）与 `account_static_eligibility_ttl_recovers_cross_instance_changes_for_three_rounds`（仅默认特性失败）失败；单独运行 3/3 通过 | 已有问题，与本次改动无关（R0 只改测试代码）。根因：前者给调度截止时间设 300ms，从请求开始计时，账号选择（PG 快照与 Redis lease）也算在内；高负载下选择本身超过 300ms，截止时间在发送前就触发（`account/mod.rs:6925`）。后者断言快照 TTL 过期的时间窗口。不在本次范围修复；每步完成时这两条若失败，需单跑 3 次全部通过才算通过 |
