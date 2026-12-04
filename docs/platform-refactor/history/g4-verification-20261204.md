# G4 Gemini适配器本地验收

基线G3 `57c15910`，仅独立worktree `../2ue_kiro.rs-platform-refactor`、分支 `feat/platform-refactor`。本步完成synthetic样本支持的适配器与本地门禁；G3真实双账号录制、官方内置模型目录仍待真实来源，不能将本地通过称为真实上游验收。

## 实现

Gemini完整适配器接入registry、真实Router、准入、上游认证/URL/body、账号探测、本地models/countTokens、usage解析/整形和平台计费。协议入口携带版本、action、framing与已剥密钥query；模型映射仅替换顶层既有字段，未映射保留原字节。SSE和JSON数组共享语义处理，数组模式关闭保活，错误事件后终流并释放源lease，首输出后截断EOF追加固定Google错误。

usage按attempt保留terminal与首提交快照，后续usage不二次整形。Gemini无creation能力：内部creation先并input，写出恒0，TTL与creation专有控制无效，成本下限只补input/cacheRead。Claude默认能力与既有golden保持。官方seed目录为空，账号测试缺少明确model/supportedModels时拒绝，不制造模型兜底。

## 验证结果与适用源码

| 门禁 | 结果 |
|---|---|
| 默认完整 | 1620通过/0失败/13忽略，2178.56s |
| 无默认首次完整 | 1612通过/8失败/13忽略；原失败保留 |
| 同无默认binary复核 | 八项孤立8/8；第二次完整1620/0/13，1188.88s |
| 独立时序 | health夹具/readiness补修后8/8，88.55s |
| 最终lint清理后Gemini | 167/167，23.47s |
| 最终lint清理后G4 | 67/67，18.50s |
| 最终golden | 两项测试通过，覆盖48个固定用例 |
| Clippy | 558≤573当前基线，且≤598 R0上限；未改基线 |
| 无默认生产check、默认debug build | 通过 |
| 两项强制checker | 模块依赖0；协议字面量0 |

全套完成时313源文件零漂移。其后修改了两项旧health测试的夹具窗口、预热等待及诊断，并清理lint；原断言条件保留，未再重复两次全套。最终定向验证覆盖这些lint接触的Gemini/G4/golden路径，最终G5/G7组合仍需完整矩阵。源码hash与全套后变化清单在[证据目录](g4-evidence-20261204/README.md)，不以旧freeze冒称最终零变化。

最终debug候选SHA256为 `71b07d4fc72eb1eea11f631a71c4c03c16b5a51624bd8507ac6eb10aafc8b6e9`。Rust1.92/jobs1，复用worktree内target，串行执行必要Cargo；运行脚本与候选均在本worktree的target内。

## 失败与边界

首次无默认八项失败包括deadline、failover、两项Gemini Router、fence恢复及early-commit事件位置。孤立与整套复跑通过不能证明首次失败的共同根因。时序门禁也有恢复末轮0/256、fast/slow分流及writer deadline失败；夹具窗口变为2秒后仍曾复现，因此不归因为单一窗口或机器load。详见[实施检查点](g4-implementation-checkpoints-20261204.md)。

Clippy首次639超基线；清理中曾误移除两项旧测试重导出，导致五处未解析符号，恢复为测试导入后558通过。旧Claude测试未改。局部带理由的`expect(result_large_err)`只记录继承的适配器错误值契约，未全局隐藏告警。

G6的UI mock结果另阶段核销，G5管理/统计候选未混入本次Rust门禁。没有真实Gemini上游、真实SDK/CLI动态或发布结果；继续G5与G7本地实施，不推送、不打tag、不发布。
