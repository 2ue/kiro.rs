# 实施进度

更新：2026-12-03。独立 worktree `../2ue_kiro.rs-platform-refactor`，分支 `feat/platform-refactor`，基于 `claude-main@4865c657`（1.0.21）。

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
| R4 | 完成 `19a7770d` | [最终验收](history/r4-verification-20261202.md) |
| R5 | 完成（本地门禁） | [请求侧/gateway/dispatch验收](history/r5-verification-20261203.md) |
| R6–R8 | 未开始 | 平台数据、调度分区、清壳 |
| R9 | 未开始 | 强制检查/文档/真实发布门禁 |
| G1–G7 | 未开始 | 第一期间真实发布后按序推进 |

## 最近验证

R5默认/无默认完整矩阵均1356/0/13 ignored（715.67s/810.13s），时序8/0（67.84s），Clippy553≤R0 598，fmt/diff与174本地链接通过；UI179/0、Vite生产构建58.95s。真实专用PG/Redis、单测试线程、Rust1.92/jobs1/共享target，所有Cargo串行。244源码冻结hash零漂移；旧1386测试、48golden及快照保留，新增7cache+1observer边界测试。

原S6失败1354/1/13、同binary定点通过与后续中断exit130、S7 Clippy692超限均完整保留于[检查点](history/r5-implementation-checkpoints-20261202.md)，没有修改旧assert/timeout或假定延迟根因。R5真实依赖环已用usage自有四端口31委托、领域质量纯值和同步observer注入收口；24依赖报告仅R8旧桥，13字面量分类待R9强制收敛。完整证据见[R5验收](history/r5-verification-20261203.md)。

## 活跃TODO

1. R6账号/UsageRecord数据层平台字段、迁移/汇总/配置包兼容，按05/08及已有纯契约实施；R5完成证据见上。
2. R6验收须证明旧结构副本迁移后全部为claude、行数不变与配置包往返；真实结果记录，不用模拟结论代替。
3. 持续R6→R9，每步门禁全部通过再中文本地提交；Cargo仅主代理Rust1.92/jobs1/共享target，克制编译。
4. R9真实发布门禁据实提出具体决策，未发布不得跨G；不推送、不打tag、不发版、不碰main或现网。
5. Gemini真实账号配置路径/环境变量名已询问未收到；G3至少两个账号与样本不可用mock替代。

## 资源与后续检索

专用PG `platform-refactor-test-pg`（35432）、Redis `platform-refactor-test-redis`（36379）保留复用；只清本轮`claude_pool_test_*`schema及专用Redis。负载新DB/Redis13/19381与39181服务已清理；不操作`kiro-rs-*-local`。全部目标完成后移除本轮容器，共享target不删。

更早历史见[归档](history/progress-through-r2-20261202.md)。Gemini草稿 `feat/gemini-protocol-draft@5ecf87ae` 仅供G4参考，不代表真实验收。R5旧预研 `/tmp/platform-refactor-r5-readonly-plan-20261202/README.md` 中permit入cache建议已被新候选纠正：保持原generate立即释放与count_tokens函数末释放，不缓存permit。
