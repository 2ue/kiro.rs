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
| R2 模型、计费与平台骨架 | 完成：`9474a323` | [验收证据](history/r2-verification-20261202.md) |
| R3 usage整形独立 | 全部门禁通过，待本地提交 | [验收证据](history/r3-verification-20261202.md) |
| R4–R8 | 未开始 | 按既定顺序 |
| R9 | 未开始 | 强制检查/文档/真实发布门禁 |
| G1–G7 | 未开始 | 平台数据、入口、真实样本、适配器、管理、控制台和端到端验收 |

R2 已集成中立契约、静态注册与 Claude 模型/价格接口、models 四模块、billing 纯计算/结果类型、O1/O3/O5、token 拆分及配置持久化解耦；旧路径与三项 listing 桥按计划保留至 R5/R8。72 个原测试函数体/断言不变。R0/R1 完整清单、历史暂停、已解决问题及旧验证路径见 [归档](history/progress-through-r2-20261202.md)。

## 最近验证结果

R3最终：默认1266/0/12 ignored（640.99s）、无默认1266/0/12 ignored（697.81s）、时序8/8（57.38s）、Clippy597≤598、UI179/179及构建4.44s、fmt/diff/链接通过。包含48golden、三类快照和真实存储迁移；源码冻结哈希一致，未改预期。

[R3验收证据](history/r3-verification-20261202.md)保留中间矩阵、前三轮时序失败及最终绿结果；[时序只读审核](history/r3-timing-audit-20261202.md)区分确定证据与未确定根因。R2详情见[R2验收](history/r2-verification-20261202.md)，更早见[归档](history/progress-through-r2-20261202.md)。

## 活跃执行与恢复

当前无Cargo/测试运行。全部验证固定Cargo与RUSTC1.92.0，共享 `/tmp/kiro-rs-rust-analyzer-target`，jobs=1且串行；本轮schema最终0、专用Redis已清理。模块/协议报告48/10过渡项，shaping内部0违规；R9全仓清零。

## 活跃 TODO

1. R3记录并中文本地提交，随后进入R4；不得提前实施后续步骤。
2. R4按03/04/05增响应侧中立契约，搬Claude stream/usage/model/errors/early/debug/history。
3. SSE一次解析保留旧各阶段多data行解析与序列化风格，冻结独立旧链证据；预研见 `/tmp/platform-refactor-r4-readonly-notes.md`。
4. 分块实施后完整门禁，再清理并提交；不放宽clippy/断言/字面量规则。
5. 持续R5→R9→G1→G7；发布与真实凭据门禁据实提问，不伪造验收。

## 测试资源与外部事项

一次性 PG `platform-refactor-test-pg`（127.0.0.1:35432，`claude_pool/claude_pool_test`）与 Redis `platform-refactor-test-redis`（127.0.0.1:36379）。只清本轮 `claude_pool_test_*` schema及此一次性Redis；不使用/清理 `kiro-rs-*-local`。全部完成后移除本轮容器。

G3 两个真实 Gemini 账号的配置路径/环境变量名已询问，尚未收到；当前不阻塞R4。草稿 `feat/gemini-protocol-draft@5ecf87ae` 的9文件/86测试仅为G4参考，未完成真实Gemini验收。第一期发布与第二期真实账号/SDK/CLI及发布结果均据实记录，不以本地构建或mock替代。
