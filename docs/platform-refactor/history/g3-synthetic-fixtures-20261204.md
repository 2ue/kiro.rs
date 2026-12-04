# G3 synthetic样本接入与真实录制边界

按持续实施与mock决定，在G2 `e48455e4` 后接入52个synthetic case：16流式、13非流式、23错误，192fixture文件；9个usage写回向量、3读向量、24策略待执行计划。全部来源显式标为synthetic、real_upstream_recording=false，无真实账号/密钥/个人信息。

样本在[tests/fixtures/gemini](../../../tests/fixtures/gemini/README.md)，确定性工具和原390项静态自检在[validation](../validation/gemini-fixtures/README.md)。原/tmp清单与仓库逐文件hash验证同；静态自检只证明结构、数学预期、分片无损和哈希，不是Rust/HTTP行为通过。G4将实际消费这些样本验证生产trait。

09原G3“至少两个真实账号录制”标准仍待验。真实模型目录/07规则实测核对及B15 SDK/CLI也未完成，不能以合成数据代替。这一提交只完成本地样本基础，后续可独立代码继续实施，不重复等待输入。

数组正式选择将在07记录：SSE原样保留[DONE]且不参与语义；array忽略注释/[DONE]，其它坏JSON走固定公开终止错误并闭合数组。
