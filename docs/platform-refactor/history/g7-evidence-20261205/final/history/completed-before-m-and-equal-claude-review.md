# 5804 runtime修复候选：已完成证据审阅

**结论：5804候选的已完成门禁和runtime结果可审阅，整体验收仍未完成。** 本报告独立于96d8历史身份，3629项只读核对；quick m与等长Claude复测保持pending，SDK CLI两项失败、usage丢失、真实录制和发布缺口明确保留。

候选SHA：`5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87`。实际读取二进制重算匹配，未执行或打包二进制。

| 已完成验证 | 原结果 | 边界 |
|---|---|---|
| 默认完整 | 1686/0/13，1022.26s | timing夹具setup修正前 |
| 无默认完整 | 1686/0/13，1270.37s | timing夹具setup修正前 |
| runtime定向 | 6/6，0.04s | 新旧runtime回归 |
| 最终timing精确 | 1/1，38.24s | 夹具setup修正后 |
| 最终timing全套 | 8/8，73.94s | 成功诊断stdout被捕获 |
| 最终Clippy | 549/573允许基线 | 非零warning |
| B2 h | 6phase、120/120测量、cleanup6/6 | 真实服务+协议mock |
| full i | 38/38、7412.250s、cleanup6/6 | 21scheduler+17overload |
| defaults l | 8/8、797.799s、cleanup6/6 | 模式与原summary一致 |
| SDK j | 42/44、cleanup11/11 | CLI两posterror仍FAIL |
| Claude k | 六场PASS、cleanup6/6 | 与旧baseline比较false保留 |

最终335项source freeze与当前文件零漂移；相对双完整时仅`src/dispatch/tests/health.rs`变化，产品源码与5804候选不变。双完整中的恢复时序测试原为ignored，修正后精确1及timing8通过，不能称最终测试源码已重跑两套完整。原timing7/1及精确0/1日志保留为历史失败。成功诊断行未显示，不能杜撰每波命中数。

B2 h与full i内嵌B2均为六phase120项测量HTTP200/正文有效，marker-arrival逐项绑定，p50/p95/p99重算一致；双向饱和测量前及测量采样符合真实global1/queue2/account1，上游held1。最终三采样完全drain、账号集合还原。full17overload逐场>=5连续原deadline内真实空闲样本，所有原verdict PASS。

## 未满足项与待完成

- SDK j Python16/16、JS16/16、CLI10/12；CLI两版都在真实首文本后收到Google503，仍exit0/resultsuccess，原oracle判SILENT_STREAM_ERROR。Python/JS真实异常503已核。未改CLI输出或断言。
- full i observer718条、717有效，最后持久化drop273338、backpressure273274；accepted=finished118001，最后writer队列排空不能消除丢弃。调度38PASS不等于usage零丢失，无法由聚合分辨具体billable损失。
- Claude k原comparisonfalse只在tools本地估算，诊断及旧false保留；等长父目录新current排队。原comparator字段不删、不归一化。
- quick m尚未完成，不归档运行中报告；等长Claude未运行结果不补写。
- 真实上游及真实录制夹具验收没有由这些本地mock门禁满足；发布相关最终条件未完成。

observer最后有效时间为`2026-12-05T10:08:05.227182+00:00`，末条端点URLError按原记录保留；该样本不代表shutdown事务审计。可选观测Redis关闭与业务Redisready不混淆。

## 小型归档范围

本包保存5804候选的已完成门禁原日志、最终source与夹具边界、h/i/l原summary/lifecycle及场景报告、j逐场SDK摘要及清理、k原报告/comparisonfalse、必要oracle、诊断和pending清单。排除96d8运行结果及其PASS、原server/mock服务正文、配置/凭据、二进制/依赖与运行中m/排队Claude。JSON转换摘要保原SHA，原字节gzip解压核对。

## 已完成身份

| 运行 | 候选SHA |
|---|---|
| h | `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87` |
| i | `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87` |
| j | `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87` |
| k | `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87` |
| l | `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87` |
