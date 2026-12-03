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
| R5 | 完成 `c0f1d437` | [请求侧/gateway/dispatch验收](history/r5-verification-20261203.md) |
| R6 | 完成 `3df1cdca` | [数据层验收](history/r6-verification-20261203.md)：完整旧结构真实迁移/幂等、HTTP配置包往返通过 |
| R7 | 完成 `bab232ef` | [调度平台分区验收](history/r7-verification-20261203.md)，双矩阵1373/0/13、quick21/defaults8及资源补证PASS |
| R8 | 完成 | [清壳验收](history/r8-verification-20261203.md)，双矩阵1373/0/13、时序8/0、Clippy551≤598、依赖0 |
| R9 | 未开始 | 强制检查/文档/真实发布门禁 |
| G1–G7 | 未开始 | 第一期间真实发布后按序推进 |

## 最近验证

R8默认/无默认完整均1373/0/13（545.78s/614.11s），独立时序8/0（58.01s），Clippy551≤598、UI179/0+生产构建、fmt/diff通过；252源码冻结零漂移。旧1408测试/6810断言全部保持，新增22SSE固定fixture断言；54旧资产原字节。模块依赖24→0，协议字面量13待R9。旧SSE独立导出两份原字节同后退役；详细失败/修正及验收见[R8](history/r8-verification-20261203.md)。

R7已提交`bab232ef`，quick21/defaults8及独立资源补证PASS，原时序失败及证据边界保留；详见[R7](history/r7-verification-20261203.md)。R6`3df1cdca`的完整旧结构合成迁移及真实配置HTTP往返见[R6](history/r6-verification-20261203.md)。

## 活跃TODO

1. R8本地提交后进入R9：收口13协议字面量报告、强制检查接CI、更新旧方案与README最终结构。
2. R9先按真实归属处理普通日志名、跨协议密钥头阻断、test-only helper和中立持久列同形问题，不改DB列/迁适配器/拼字串躲检查；保持完整SQL字节与旧迁移checksum。
3. Goal工具仍返回此前blocked且没有恢复接口；完整目标保留，实际已恢复推进，不把旧工具状态当新阻塞。
4. 持续R8→R9；R9真实发布门禁按既定约束据实处理，不推送、不打tag、不发版、不碰main或现网。
5. Gemini真实账号配置路径/环境变量名尚未提供；G3至少两个账号与样本、R9/G7真实发布不以本轮R6合成数据决定替代。

## 资源与后续检索

专用PG `platform-refactor-test-pg`（35432）、Redis `platform-refactor-test-redis`（36379）保留复用；只清本轮`claude_pool_test_*`schema及专用Redis。负载新DB/Redis13/19381与39181服务已清理；不操作`kiro-rs-*-local`。全部目标完成后移除本轮容器，共享target不删。

更早历史见[归档](history/progress-through-r2-20261202.md)。Gemini草稿 `feat/gemini-protocol-draft@5ecf87ae` 仅供G4参考，不代表真实验收。R5旧预研 `/tmp/platform-refactor-r5-readonly-plan-20261202/README.md` 中permit入cache建议已被新候选纠正：保持原generate立即释放与count_tokens函数末释放，不缓存permit。
