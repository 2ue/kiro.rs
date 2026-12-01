# R0–R2 进度与验证历史（2026-12-02）

角色：实施历史与原始交接证据。状态：已归档，当前状态以 [PROGRESS](../PROGRESS.md) 为准。来源：2026-12-02 归档前 PROGRESS 全文；原始段落、数值、日志路径和旧句柄全部保留，只有相对链接因移动调整。

## 归档时的最新验证事实

- R2 默认首轮全量：1260 通过 / 2 失败 / 12 ignored（373.10s）；两项失败在低负载下逐项三轮共 6/6 通过。
- R2 无默认首轮全量：1261 通过 / 1 失败 / 12 ignored（673.08s）；失败项在低负载下三轮 3/3 通过。
- 8 项时序首轮为 7 通过 / 1 失败；失败的恢复流量项单独三轮全部通过。首轮结果与单项复测分别保留，未把复测当成完整绿矩阵。
- 后续默认完整复验在运行中因外部机器负载由约 35 升至 150、新增时限/并发失败而中断；会话 `73459` 退出 254，默认测试二进制退出 -2。该批无完整通过结果；无默认完整复验尚未启动。
- 旧进度中的会话 `48740`、`85348`、`80644` 及“默认全量正在运行”是当时状态，现已过时，不得据此重复轮询或启动同一批次。
- clippy 会话 `86471` 仍在运行（Rust 1.92.0，jobs=1，nice=10，`--update`）；只有退出成功且告警总数 ≤598 才能计为通过，当前结果留待主代理回填。
- UI 179/179 测试及生产构建通过；完整 Rust 双矩阵、最终时序门禁、clippy、清理和本地 R2 提交仍待收束。

## 归档前 PROGRESS 原文

以下保留全部原证据。此快照内的“当前”“下一项”“运行中”和旧句柄只描述记录时刻，不能覆盖上面的最新事实或当前进度。

# 实施进度

分支 `feat/platform-refactor`，worktree `../2ue_kiro.rs-platform-refactor`，从 `claude-main@4865c657`（1.0.21）切出。实现文档行号以 `6ed4599d`（1.0.19）为准；两者之间只改了 `admin/service.rs`、新增 `admin/usage_identity.rs` 与前端，`account/`、`anthropic/`、`model/`、`storage/`、`main.rs` 行号不变。

## 当前步骤

R2 模型、计费与平台骨架

## 步骤状态

| 步骤 | 状态 | 提交 |
|---|---|---|
| R0 准备 | 完成 | 见 git log |
| R1 骨架与无依赖模块搬移 | 完成 | 见 git log |
| R2 模型、计费与平台骨架 | 进行中（接口契约已接受，实施/验收未完成） | 未提交 |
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

## R2 当前交接（2026-12-02）

- 本轮由 Codex 直接接手续做，未调用 Claude 执行。仅修改本 worktree；main、claude-main 与其他任务工作区保持原状。
- 已有配置持久化解耦继续保留：`RuntimeConfigPersistence` 位于 config，由 PostgreSQL 实现。
- O1/O3 删除复核完成；补完 `token.rs` → `common/tokens.rs` 与 `platform/claude/tokens.rs` 拆分，22 个保留函数体不变、6 个原测试断言不变。旧 token 路径重导出待 R8 删除。
- 价格拆分至 billing，Claude 来源在适配器；`PricingSource` trait 在 platform，价格与用量字段入 common/contracts。默认目录通过静态注册接口获取来源；12 项原测试不变。
- 唯一归一实现位于 common/model_id，models/id 重导出。models/{catalog,resolution,mapping,support} 已集成；模型解析、变体与 seed 在 Claude 适配器。RouteRule::allows_model 实现已移 models，config 不再依赖 account。旧路径和三个 listing 方法兼容桥保留至后续步骤。
- 账单结果类型与兼容反序列化、纯计费计算进入 billing/account_billing；capture 选择、加锁、估算和元数据回填留调用方，公式与字段不变。
- Platform/IngressProtocol 与请求事实入 common/contracts；静态注册表和 Claude 模型/价格接口已集成，不含未实现占位。依赖脚本已收紧对具体适配器的引用，仅 registry 可组合实现。
- 验证采用 Rust 1.92.0、共享 `/tmp/kiro-rs-rust-analyzer-target`、`CARGO_BUILD_JOBS=2` 串行运行。本轮不重复已通过的 R1 全量；R2 整步完成才运行完整门禁。
- 已接受契约（2026-12-02）：common/contracts 纯值、模型规则单向依赖、静态注册组合根/app 服务装配与 billing 纯计费边界；[最终契约](../R2-接口契约修正建议.md) 已同步 02/03/04/05。
- Goal 已通过官方 thread/goal/set 恢复为 active，并由 get_goal 复核；原目标保持完整。
- 下一目标：R2 整步验证（默认/无默认全量、时序、clippy、前端），通过后本地提交；当前不进入 R3。

### 已有验证结果（新集成回归正在进行）

- `cargo +1.92.0 check --locked --bin claude-pool --tests --message-format=short`：通过。首次 1 分 54 秒；清理重导出未用导入、搬入通用模型映射后以 jobs=1 复验，退出 0、1 分钟，最终版本与测试代码均编译成功。日志 `/tmp/platform-refactor-r2-check-final.log`。
- 2026-12-02 新契约集成 `cargo +1.92.0 check --tests` 通过（6 分 45 秒，含依赖重新生成）；当前默认全量测试在单任务编译、4 测试线程下运行，日志 `/tmp/platform-refactor-r2-default-tests.log`。首次因测试兼容重导出被收窄而编译失败，已恢复测试构建公开重导出；重跑会话句柄 `48740`（原句柄 `85348` 已终止），下一轮先核实句柄/进程再操作，不重复启动。
- `cargo +1.92.0 fmt --all -- --check`：通过；`git diff --check` 与本轮新增/修改计划文件的相对链接检查通过。
- 独立只读审核及脚本对照：72 个原单元测试函数体/断言不变（模型目录36、价格12、映射6、支持列表12、token6）；golden 与快照文件未改。目录/匹配无原函数遗失，价格候选、manual 同步优先级、空模型行为不变。
- 针对性测试（token、价格、模型、count_tokens、golden、快照）在依赖编译阶段中断，**没有测试结果，不能计为通过**。机器负载由约 26 升到 156，按本轮“克制编译”要求，仅向本轮 cargo test 及其两个编译子进程发信号，退出 130；共享缓存保留，未清理其他任务产物。
- 未运行无默认特性检查、完整双矩阵、clippy、前端或真实客户端验收；R2 未完成，未提交。
- 模块检查当前为 46 条过渡违规，协议字面量 10 条；仅报告、不放宽规则。R9 必须清零。

### 当前执行与下一项（2026-12-02 03:55）

- 两矩阵首轮已结束：默认1260/2/12 ignored（373.10s）；无默认1261/1/12 ignored（673.08s）。golden48、三类快照、模型/价格/管理/迁移通过；失败都是50ms/300ms调度时限用例，高负载时出现wait_timeout或发送前截止。
- 默认两失败低负载约36–40逐项三轮6/6通过；无默认一个失败低负载约6三轮3/3通过。日志 `/tmp/platform-refactor-r2-{default,no-default}-retries.log`，均记录二进制SHA256。未改断言、未加已知失败豁免。
- 当前低负载复验批次会话 `80644`：先8项时序测试，再默认完整矩阵、无默认完整矩阵，复用现成二进制、2测试线程，不调用Cargo；任一失败则停止后续批次并保留日志。日志 `/tmp/platform-refactor-r2-timing-tests.log`、`/tmp/platform-refactor-r2-{default,no-default}-full-recheck.log`。必须先轮询此句柄，不重复启动。
- UI门禁完成：冻结离线安装174包、锁文件/版本未变；179/179测试通过；Vite生产构建通过（13.90s）。日志 `/tmp/platform-refactor-r2-ui-{install,tests,build}.log`。
- 待执行：当前复验通过 → clippy1.92.0（≤598，重排路径基线）→ fmt/diff与模块报告 → 清理本轮一次性测试schema/Redis → 本地中文提交R2。当前不进入R3。
- G3两个真实Gemini账号的配置路径/环境变量名已异步询问，尚未收到；不影响当前R2持续实施。

### 已接受契约与后续门禁

2026-12-02 已授权按推荐契约正式实施，原接口依赖歧义已由 [最终契约](../R2-接口契约修正建议.md) 和 02/03/04/05 定点更新收束；该事项不再阻塞 R2。源码与检查脚本仍须逐项实现并验证，状态不得提前标完成。

本轮只本地实施/验证/提交，不推送、不打 tag、不发版。R9 第一期发布、G3 真实 Gemini 账号/样本及 G7 发布保留事实门禁，缺失真实结果时如实记录并提出具体所需信息。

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
| 2 | `config` 只能依赖 `common`，但 `RuntimeConfigStore` 需要读写 PostgreSQL | 已解决（用户 2026-12-01 确认采用最好的方式）：`config/runtime.rs` 定义持久化接口 `RuntimeConfigPersistence`，`PostgresStore` 在 `storage/postgres/config.rs` 实现它，`RuntimeConfigStore` 只持有 trait 对象。依赖方向变为 `storage → config`；`RuntimeConfigStore` 仍在 `config`，所有调用方不变。文档 02、03、04 已同步 |
| 3 | 依赖检查新增 3 条：`config/routes.rs -> account`（`route_model_rule_allows`）、`config/admission.rs -> anthropic`（`KeyUsageLimit`）、`config/prompt_injection/mod.rs -> model`（测试代码里的旧路径） | 前两条是原有反向依赖，文档已安排在 R2（`route_model_rule_allows` → `models::support`）与 R5（`KeyUsageLimit` 随 `request_key_limits` → `gateway`，届时 `KeyUsageLimit` 类型需留在 `config/admission.rs`）处理；第三条在 R8 删除过渡重导出时一并改为新路径。R9 强制模式前必须清零 |

| # | 问题 | 结论 |
|---|---|---|
| 1 | 全量测试在机器负载 60–150 时，`account_non_stream_response_after_dispatch_deadline_is_not_cut_off`（默认特性与无默认特性都失败）与 `account_static_eligibility_ttl_recovers_cross_instance_changes_for_three_rounds`（仅默认特性失败）失败；单独运行 3/3 通过 | 已有问题，与本次改动无关（R0 只改测试代码）。根因：前者给调度截止时间设 300ms，从请求开始计时，账号选择（PG 快照与 Redis lease）也算在内；高负载下选择本身超过 300ms，截止时间在发送前就触发（`account/mod.rs:6925`）。后者断言快照 TTL 过期的时间窗口。不在本次范围修复；每步完成时这两条若失败，需单跑 3 次全部通过才算通过 |
