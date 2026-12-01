# 实施进度

更新：2026-12-02。分支 `feat/platform-refactor`，worktree `../2ue_kiro.rs-platform-refactor`，基于 `claude-main@4865c657`（1.0.21）；迁移表原行号基于 `6ed4599d`（1.0.19）。

## 目标与执行边界

按 R2→R9→G1→G7 完成平台重构、Gemini 协议账号、前后端平台区分及 usage 整形。Gemini `has_cache_creation=false`，缓存写入恒为 0 并回 input，成本下限只补 input 与 cacheRead；Claude 既有行为及 48 golden 保持不变。

每步完成全部门禁后中文本地提交（含 Co-Authored-By）；不推送、不打 tag、不发版、不修改 main 或现网。R9 第一期发布、G3 至少两个真实 Gemini 账号及样本、G7 发布仍是独立事实门禁。接口契约已接受，无需再次询问；[最终契约](R2-接口契约修正建议.md)、[完整步骤](05-第一期实施步骤.md)、[第二期步骤](09-第二期实施步骤.md)、[验收](10-验收.md) 继续约束实施。

## 当前阶段与已完成证据

| 步骤 | 状态 | 证据 / 下一目标 |
|---|---|---|
| R0 准备 | 完成 | `3946a228`；golden/快照/检查基线；clippy N0=598 |
| R1 骨架搬移 | 完成 | `5b25ec5f`；双矩阵各1264通过、时序8通过、clippy598 |
| R2 模型、计费与平台骨架 | 全部门禁通过，待本地提交 | [验收证据](history/r2-verification-20261202.md) |
| R3–R8 | 未开始 | 按既定顺序，R2 完成前不进入 R3 |
| R9 | 未开始 | 强制检查/文档/真实发布门禁 |
| G1–G7 | 未开始 | 平台数据、入口、真实样本、适配器、管理、控制台和端到端验收 |

R2 已集成中立契约、静态注册与 Claude 模型/价格接口、models 四模块、billing 纯计算/结果类型、O1/O3/O5、token 拆分及配置持久化解耦；旧路径与三项 listing 桥按计划保留至 R5/R8。72 个原测试函数体/断言不变。R0/R1 完整清单、历史暂停、已解决问题及旧验证路径见 [归档](history/progress-through-r2-20261202.md)。

## 最近验证结果

R2最终：默认1262/0/12 ignored（597.67s）、无默认1262/0/12 ignored（711.07s）、时序8/8（62.54s）、Clippy597≤598、UI179/179及生产构建通过；fmt/diff/文档链接通过。包含48 golden、三类快照和真实PG/Redis迁移测试，预期文件与原72项测试断言未改。模块/协议检查仍为46/10条过渡项，R9清零。

完整结果、源码/二进制/日志哈希路径与清理见 [R2验收证据](history/r2-verification-20261202.md)。早期失败、中断与单项复测见 [历史归档](history/progress-through-r2-20261202.md)。

## 活跃执行与恢复

无Cargo或测试批次在运行。全部R2验证固定Rust1.92.0、共享 `/tmp/kiro-rs-rust-analyzer-target`，jobs=1且串行；避免PATH中的Homebrew Rust覆盖固定工具链。每步源码完整后再运行门禁。

## 活跃 TODO

1. R2更新记录并中文本地提交，随后进入R3；不得提前跳步。
2. R3先收束文档边界：策略预编译位于请求运行时层、协议JSON壳归适配器、纯canonical工具共享且无反向依赖。
3. 按03/04/05/06逐块迁移R3，保留算法、种子和提交顺序；完成后全门禁再提交。
4. 各批仅清理本轮隔离测试数据，继续保留共享target与其他任务状态。
5. 持续推进R4→R9→G1→G7；发布和真实凭据门禁据实提问，不伪造验收。

## 测试资源与外部事项

一次性 PG `platform-refactor-test-pg`（127.0.0.1:35432，`claude_pool/claude_pool_test`）与 Redis `platform-refactor-test-redis`（127.0.0.1:36379）。只清本轮 `claude_pool_test_*` schema及此一次性Redis；不使用/清理 `kiro-rs-*-local`。全部完成后移除本轮容器。

G3 两个真实 Gemini 账号的配置路径/环境变量名已询问，尚未收到；当前不阻塞R2。草稿 `feat/gemini-protocol-draft@5ecf87ae` 的9文件/86测试仅为G4参考，未完成真实Gemini验收。第一期发布与第二期真实账号/SDK/CLI及发布结果均据实记录，不以本地构建或mock替代。
