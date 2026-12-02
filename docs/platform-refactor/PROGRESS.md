# 实施进度

更新：2026-12-02。独立 worktree `../2ue_kiro.rs-platform-refactor`，分支 `feat/platform-refactor`，基于 `claude-main@4865c657`（1.0.21）。

## 目标与边界

按 R2→R9→G1→G7 完成平台重构、Gemini账号、前后端平台区分及usage整形。Gemini `has_cache_creation=false`，缓存写入恒为0并回input，成本下限只补input/cacheRead；Claude既有行为及48golden保持。

每步全部门禁通过后中文本地提交（含Co-Authored-By）；不推送、不打tag、不发版、不修改main或现网。R9第一期真实发布为G阶段前置门禁；G3两个真实Gemini账号/录制样本与G7发布均需真实结果及相应授权。接口权威为[已接受契约](R2-接口契约修正建议.md)与[完整步骤](05-第一期实施步骤.md)，第二期见[09](09-第二期实施步骤.md)。

## 当前阶段

| 步骤 | 状态 | 证据 / 下一目标 |
|---|---|---|
| R0 | 完成 `3946a228` | 基线Clippy598，golden/快照与检查脚本 |
| R1 | 完成 `5b25ec5f` | 骨架与无依赖模块搬移 |
| R2 | 完成 `9474a323` | [模型/计费/骨架验收](history/r2-verification-20261202.md) |
| R3 | 完成 `68602649` | [usage整形验收](history/r3-verification-20261202.md) |
| R4 | 全部门禁通过，待本地提交 | [最终验收](history/r4-verification-20261202.md) |
| R5 | 下一目标，尚未实施 | 请求侧适配器、gateway、dispatch拆分 |
| R6–R8 | 未开始 | 平台数据、调度分区、清壳 |
| R9 | 未开始 | 强制检查/文档/真实发布门禁 |
| G1–G7 | 未开始 | 第一期间真实发布后按序推进 |

## 最近验证

R4最终默认/无默认均1348/0/13 ignored（1314.43s/1184.50s），时序完整复测8/0（70.57s），Clippy586≤598、fmt/diff/159文档链接通过；UI179/0、构建23.90s。完整quick16scheduler+5overload全PASS、独立cleanup0；相同冻结debug服务单queue资源补证PASS，客户端退出后下游连接回1、other24，usage backlog30s清零，100s RSS31.2MiB/FD57。CPU短测1.02→0.73s仅debug处理链单轮、不含yield guard。

失败和工具限制完整保留于[实施检查点](history/r4-implementation-checkpoints-20261202.md)。三storage cutoff构造改取PG时钟；nonstream budget前真实依赖预热；旧assert/超时/生产SQL不变。冻结SSE oracle SHA保持；最终源码hash `/tmp/platform-refactor-r4-prewarm-source-hashes.json`，运行索引 `/tmp/platform-refactor-r4-verification.json`。

## 活跃TODO

1. R4最终证据/清理复查后中文本地提交，不push。
2. R5按现有文档与真实调用落实接口；先确定共享上下文/budget、纯patch、ProtocolAccountView方向和异步feature/count生命周期。只读候选 `/tmp/platform-refactor-r5-contract-candidate/README.md`，尚未编译/集成。
3. R5每批最小定向验证，最后全部通用门禁；Cargo主代理串行、Rust1.92/jobs1/共享target，不随子代理并发编译。
4. 持续R5→R9；真实发布门禁据实提出具体决策，未发布不得跨G。
5. Gemini真实账号配置路径/环境变量名已询问未收到；G3至少两个账号与样本不可用mock替代。

## 资源与后续检索

专用PG `platform-refactor-test-pg`（35432）、Redis `platform-refactor-test-redis`（36379）保留复用；只清本轮`claude_pool_test_*`schema及专用Redis。负载新DB/Redis13/19381与39181服务已清理；不操作`kiro-rs-*-local`。全部目标完成后移除本轮容器，共享target不删。

更早历史见[归档](history/progress-through-r2-20261202.md)。Gemini草稿 `feat/gemini-protocol-draft@5ecf87ae` 仅供G4参考，不代表真实验收。R5旧预研 `/tmp/platform-refactor-r5-readonly-plan-20261202/README.md` 中permit入cache建议已被新候选纠正：保持原generate立即释放与count_tokens函数末释放，不缓存permit。
