# B15 官方SDK最终轮只读证据审计

结论：**B15仍未通过**。`runtime/sdk-official-final-20261205-b` 的44项全部存在且无重复；42 PASS、2 FAIL。Python16/16、官方JS3.7.0 16/16、Gemini CLI10/12，剩余失败是v1beta与v1的CLI posterror：客户端收到首文本和真实Google503后，仍exit0并报告success。没有更改oracle或追溯改判。

本审计只读现有JSON、wire capture、CLI stdout/network和依赖metadata，完成89项一致性核对；没有运行服务、DB、Cargo、CLI或SDK请求。逐项来源SHA与检查结果见 [b15-final-review.json](./b15-final-review.json)。可复查脚本在 `archive-tools/audit-b15-final.py`，它只读取指定本轮文件。

## 完整性与版本

| 客户端 | v1beta / v1场景 | 实际数量 | PASS / FAIL |
|---|---|---:|---:|
| Python google-genai1.75.0 | normal、stream、tool、countTokens、models、failover、heartbeat、posterror | 16 | 16 / 0 |
| JS @google/genai3.7.0 | 同上 | 16 | 16 / 0 |
| Gemini CLI0.36.0 | normal、stream、cli-tool、failover、heartbeat、posterror | 12 | 10 / 2 |

每个客户端的版本×场景集合均精确相等，无缺场/重复。lifecycle中的`matrixComplete=false`来自“全成功”聚合器拒绝CLI非零，并不表示44项缺失；实际matrixExit=1、allRequestedCasesPass=false均保持。

JS实际执行路径为 `js-sdk-review/runtime-3.7.0/node_modules/@google/genai`，js-results与matrix-results的name/version/path一致。当前只读metadata再次核对：package SHA `4670ad19f1ff2d7adcc88254d6a097191decab19cf286a831c149bce377a551d`、entry SHA `83e678e7c7bf1451369ddec93890deac7e02f25b9343889a874e305d74f0b1bd`，均与结果记录一致。没有用原2.27失败报告替换本轮3.7结果。

候选binary SHA为 `96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7`；lifecycle确认PID映射该副本、结束后输入candidate完整性成立。审计不重新启动binary或只靠version推断来源。

## 流中错误的真实wire与客户端行为

三客户端、两API版本的6个posterror捕获均严格有序：先`data: candidates...text=G7_BEFORE_ERROR`，随后独立`data: {"error":{"code":503,...,"status":"UNAVAILABLE"}}`。公开错误对象顶层只有error，mock记录先data再google-error；audit JSON保每份wire的SHA、长度及两个语义对象，未包装或模拟客户端异常。

Python两次实际抛`ServerError`、code503，保留首文本，均PASS。官方JS3.7两次实际抛`ApiError`、status503、message含UNAVAILABLE，保留首文本，均PASS；不是runner在收到普通error对象后合成异常。

CLI两次均收到同形wire并输出`G7_BEFORE_ERROR`，后接`type=result,status=success`、exit0，没有结构化error，terminal tokens均0。因此原严格oracle正确记 `SILENT_STREAM_ERROR: CLI returned success after Google error`，不能宣称“客户端接受了流中错误”。这是剩余B15未通过项，不是清理失败或网络噪声。

## 网络、heartbeat、工具与切号

12场CLI各一份network日志，均恰好一次guard-installed、blocked事件0、timedOut=false；内嵌WASM仅作为embedded-data，所有实际业务连接仍loopback。不能由无blocked推断其它未运行客户端情形，但本轮CLI守卫检查已通过。

三客户端两版本的6个heartbeat均PASS：mock确实发出comment，下游原始capture非空且无comment行，keepalivePolicy=disabled，正常文本与正数input/output终态usage成立。它们没有被跳过或按空流放行。

6个failover均有先503后不同accountHash成功的真实mock事件；6个工具场景均有有效functionResponse配对，CLI两版本同时证明真实list_directory与read_file返回fixture内容。审计检查这些事件，不仅复用PASS标签。

## 真实dispatch统计与清理

postflight在matrix失败后仍实际运行并通过：Gemini summary43请求、Gemini overview44请求，Claude summary0；三响应platform与coverage.platform正确、totalsExact与r6SourceExact均true，Gemini缓存写入计数为0。两个统计接口顺序查询时异步记录继续落盘，43/44不是同一快照，不声称精确计数相等。它证明真实SDK dispatch写入了平台summary/overview，没有直接SQL构造rollup。

11项生命周期清理全部通过：matrix、gateway、mock、owned schema、精确观测namespace、owned业务Redis、config、输入candidate完整性、39488/39487/36380 listener释放。listenerPostflight三列表均空，当前只读检查config确实不存在；本审计没有另执行DB/container命令，远端清理事实以已捕获lifecycle为证。

## 归档状态

`archive-tools/final-spec.template.json` 的5项FINAL-SDK占位已全部落到本实际目录，补入matrix实际版本来源及本审计报告；状态为B15实测未通过、其它最终门禁pending。原首轮44项FAIL计数、首轮B2失败与默认全套4FAIL继续保留，不覆盖早期预览。

当前不能关闭B15或G7目标。后续若更换CLI版本或采取正式协议决策，需要新owned结果与清楚版本来源；本审计不修改客户端、产品或验收阈值。
