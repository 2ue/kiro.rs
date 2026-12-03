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
| R7 | 完成（待本地提交） | [调度平台分区验收](history/r7-verification-20261203.md)，双矩阵1373/0/13、quick21/defaults8及资源补证PASS |
| R8 | 未开始 | 旧桥与目录清壳 |
| R9 | 未开始 | 强制检查/文档/真实发布门禁 |
| G1–G7 | 未开始 | 第一期间真实发布后按序推进 |

## 最近验证

R7源码已冻结：默认及无默认完整矩阵重跑均1373/0/13（1530.54s/991.76s），原首轮默认1371/2/13、无默认1372/1/13及同binary定点复核全部保留于[R7检查点](history/r7-implementation-checkpoints-20261203.md)。未调整旧断言/timeout/known清单；54golden/快照/脚本资产保持，245源码hash无漂移。UI179/0+生产构建12.99s；独立时序最终8/0（71.41s，Redis14），Redis15原两轮7/1保留且根因未确认；Clippy553≤598、fmt与普通binary冻结已过，quick21/defaults8及独立资源补证PASS，三实例清理全过，R7待本地提交。

R6完成`3df1cdca`：双矩阵1365/0/13、时序8/0、Clippy553≤598、完整R5旧结构合成迁移/幂等与10项真实HTTP配置往返通过；详见[R6验收](history/r6-verification-20261203.md)。

## 活跃TODO

1. R7全部门禁完成后中文本地提交，再进入R8：删除旧桥/目录、迁移残留12个模型测试、退役legacy SSE oracle并保固定预期保护。
2. R8先盘点旧路径、测试名称/断言及54保护资产；按[04](04-文件迁移表.md)与[03](03-模块设计.md)处理归属，不将旧SSE两端改成当前实现自比。
3. Goal工具仍返回此前blocked且没有恢复接口；完整目标保留，实际已恢复推进，不把旧工具状态当新阻塞。
4. 持续R8→R9；R9真实发布门禁按既定约束据实处理，不推送、不打tag、不发版、不碰main或现网。
5. Gemini真实账号配置路径/环境变量名尚未提供；G3至少两个账号与样本、R9/G7真实发布不以本轮R6合成数据决定替代。

## 资源与后续检索

专用PG `platform-refactor-test-pg`（35432）、Redis `platform-refactor-test-redis`（36379）保留复用；只清本轮`claude_pool_test_*`schema及专用Redis。负载新DB/Redis13/19381与39181服务已清理；不操作`kiro-rs-*-local`。全部目标完成后移除本轮容器，共享target不删。

更早历史见[归档](history/progress-through-r2-20261202.md)。Gemini草稿 `feat/gemini-protocol-draft@5ecf87ae` 仅供G4参考，不代表真实验收。R5旧预研 `/tmp/platform-refactor-r5-readonly-plan-20261202/README.md` 中permit入cache建议已被新候选纠正：保持原generate立即释放与count_tokens函数末释放，不缓存permit。
