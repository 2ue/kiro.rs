# 空回计费紧急修复

日期：2026-12-01。工作树：`kiro.rs-empty-response-billing`，分支 `fix/empty-response-billing`。基线：最新 `origin/main` 0.0.273 / `ff4525f4`。

## 授权与范围

按最新任务调整，优先修复完全空回计费与异常部分输出计费，验证后马上发布。协议转换、场景重试、强制换号和账号保护留在独立 `kiro.rs-empty-response-policy` 工作树，不能混入本次补丁。生产服务部署不属于本次发布动作。

## 多来源证据

本次修复不以单个request ID作为总体结论：

- 完整一小时usage（09:54—10:54 UTC）：22486条，4138条refusal的reported output为0，但保留输入/cache费用，估算费用合计404.63110336USD；未核验下游实际余额扣款。
- 两段抓包合计12分24秒、已停止，965个CONTENT_FILTERED帧涵盖949个模型访问受限、5个REASONING_EXTRACTION、4个CYBER、7个BIO；不能将帧数直接当完整请求比例。
- 抓包有thinking-only＋1字符合成空格的样本，reported output为73，客户端没有有效回答。因此不能仅按outputTokens>0决定收费。
- 有上游产生正文但抓包边界缺下游交付的样本，说明必须区分上游产生与实际准备交付。
- 生产代码把refusal按success结算，普通error全归零，分别造成零有效交付收费与部分输出可能不收费。
- 社区与协议问题的完整分析保留在另一worktree，本次不尝试用计费补丁修复误拦截根因。

## 修改方案

1. 共用过滤后交付统计：非空白text、完成的合法tool生命周期、server tool结果属于有效交付；thinking、metadata、ping、合成空格、不完整tool不属于有效回答。
2. 零有效交付：input/cache/output计费用量全0；原始上游usage与原始成本仍保留为诊断。
3. 已交付部分有效回答后拒答、读流失败或取消：仅按已交付正文/完整工具估算output，input/cache为0；不按上游metadata中的整轮output或thinking收费。
4. 正常完整回答继续使用现有正常usage、cache与价格规则；合法tool-only、空参数工具、WebSearch0结果不误判为空。
5. 流式message_start的usage先发0，最终message_delta权威结算；错误前的usage更新不声明正常stop或message_stop。
6. 本地/外部池、流式/非流式均在现有usage投影、零用量修复、倍率及成本下限之后强制结算，防止空回再次被补成有费。
7. 不改变重试次数、账号选择、thinking历史转换、refusal终态或生产配置。

## 客户端usage变化

message_start在尚无有效输出时保持0；正常响应的最终message_delta仍提供完整input/cache/output，长流过程中界面可能暂时显示0输入。异常部分输出在error前发送不含stop_reason的usage结算，不伪造成功完成。thinking-only即使上游output_tokens非0，也不构成有效回答。

## 验证与发布

验证结果、候选二进制hash、发布提交和CI结果在完成后补录。所有Cargo命令通过项目scoped wrapper执行；临时构建由wrapper清理。实际客户端交付的本地可观察边界为服务准备发出并由body消费的事件，无法证明客户端已阅读。断连后无法向已经断开的收费网关补送usage，真实收费网关仍需按本服务的最终usage合同消费。


## 后续独立修复

完整分析、社区修复对照和场景恢复设计位于 `kiro.rs-empty-response-policy` 工作树：`docs/analysis/k1-empty-response-and-safeguards-20261201.md` 与 `docs/plantree/plans/rust-runtime-scheduler-stabilization/topics/empty-response-policy-and-billing.md`。本补丁没有接入上述恢复配置，也没有修改fast或priority选择。


## 本地回归结果

2026-12-01：scoped Cargo，no-default-features：Anthropic模块1361 passed / 0 failed / 3 ignored；外部池模块442 passed / 0 failed / 7 ignored。覆盖本次新增refusal流/非流端到端、thinking-only/占位、有效工具、部分错误结算与正常cache usage回归。初次全量测试发现旧初始usage/错误终态断言需同步；另有XML fixture原本只形成thinking却断言有费，已改成明确正文以验证分片一致性。没有将中断的全量运行记作通过。


## 候选运行验证

- 指定实例127.0.0.1:19023，使用原项目config/PG/Redis，在原地替换为冻结候选；未启动第二个kiro服务。候选SHA-256：`04508b464ccfc82f8cc7585a9135c881c2f7a29ba68e1cb1bc0b8c16d9fc91ab`。
- HTTP流式/非流式各3场景全部通过。持久化usage同时核对：空refusal estimatedCostUsd=0、billable/cache/output全0，原始成本0.01821保留；partial正文abcd output=1、input/cache=0；正常完整回答保留原有完整usage和0.01821估算费。
- 真实Claude Code CLI 2.1.280针对可控上游运行：正常返回billing-ok；空refusal结果usage全0；partial refusal保留abcd且仅output=1。refusal CLI退出1是预期终态，没有改写成成功答案；不能将CLI result subtype单独视作调用成功。
- 并发8试跑命中测试实例既有429准入，未计通过；降到并发2后12次混合请求全部通过，恢复验证通过。
- 临时fake上游已停止、测试外部池已删除、externalPools配置已恢复关闭。原测试实例无真实凭据，未将此轮标为真实Kiro上游验证。
- 运行摘要见同目录evidence；没有保存CLI原始正文或密钥。CI将执行default/no-default及版本和镜像门禁。
