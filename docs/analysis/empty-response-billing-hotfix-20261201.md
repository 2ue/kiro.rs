> 2026-12-02 更新：按最终指令，已完成的计费与协议修复同轮合并发布；main `v0.0.274` / `ef936041`，镜像workflow `46690856463` 已成功发布 amd64、arm64 和 manifest，见[发布证据](evidence/k1-safeguards-20261201/release-main-274.json)。后续重试与账号健康继续独立批次；下文的原始分阶段说明按本条最新发布事实读取。

# 空回计费紧急修复

日期：2026-12-01。工作树：`kiro.rs-empty-response-billing`，分支 `fix/empty-response-billing`。基线：最新 `origin/main` 0.0.273 / `ff4525f4`。

## 授权与范围

按最新任务调整，优先修复完全空回计费与异常部分输出计费，验证后马上发布。协议转换、场景重试、强制换号和账号保护留在独立 `kiro.rs-empty-response-policy` 工作树，不能混入本次补丁。生产服务部署不属于本次发布动作。

## 多来源证据

本次修复不以单个request ID作为总体结论：

- 完整一小时usage（09:54—10:54 UTC）：22486条，4138条refusal的reported output为0，但保留输入/cache费用，估算费用合计404.63110336USD；未核验下游实际余额扣款。
- 两段抓包合计12分24秒、已停止，965个CONTENT_FILTERED帧涵盖949个模型访问受限、5个REASONING_EXTRACTION、4个CYBER、7个BIO；不能将帧数直接当完整请求比例。
- 抓包有thinking-only＋1字符合成空格的样本，reported output为73，客户端没有正文；按最新口径实际下发的thinking也属于计费输出，omitted隐藏thinking及合成空格不算。不能仅按上游outputTokens>0决定收费。
- 有上游产生正文但抓包边界缺下游交付的样本，说明必须区分上游产生与实际准备交付。
- 生产代码把refusal按success结算，普通error全归零，分别造成零有效交付收费与部分输出可能不收费。
- 社区与协议问题的完整分析保留在另一worktree，本次不尝试用计费补丁修复误拦截根因。

## 修改方案

1. 共用过滤后交付统计：非空白text、实际下发thinking/redacted thinking、完成的合法tool生命周期、server tool结果属于有效交付；omitted空thinking、仅signature、metadata、ping、合成空格、不完整tool不属于有效交付。
2. 零有效交付：input/cache/output计费用量全0；原始上游usage、原始成本及原始kiro积分仍保留；usage状态为error、errorType为empty_response。
3. 已交付部分有效回答后拒答、读流失败或取消：仅按已交付正文/thinking/完整工具估算output，input/cache为0；不按上游metadata中的整轮output收费。
4. 正常完整回答继续使用现有正常usage、cache与价格规则；合法tool-only、空参数工具、WebSearch0结果不误判为空。
5. 流式message_start的usage先发0，最终message_delta权威结算；错误前的usage更新不声明正常stop或message_stop。
6. 本地/外部池、流式/非流式均在现有usage投影、零用量修复、倍率及成本下限之后强制结算，防止空回再次被补成有费。
7. 不改变重试次数、账号选择、thinking历史转换、refusal对外终态或生产配置。usage落库状态独立反映真正零交付错误。

## 客户端usage变化

message_start在尚无有效输出时保持0；正常响应的最终message_delta仍提供完整input/cache/output，长流过程中界面可能暂时显示0输入。异常部分输出在error前发送不含stop_reason的usage结算，不伪造成功完成。thinking-only实际下发后需要计费；omitted隐藏thinking、空thinking和空白占位没有实际输出，零费。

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


## 最新口径补修与CI回归

首次main Quality Gate在真实PG集成环境发现5个external回归：3个旧初始usage/部分交付断言，以及early-commit输入补全使用了已清零message_start。现保留过滤、投影后尚未清零的start usage，最终正常message_delta缺输入字段时继续正确补全；真正空回和异常部分输出已经明确写全零输入字段，不会被补回费用。真实PG/Redis环境将运行对应模块，不能将缺存储时跳过的测试算成已验证。

原始kiroMeteringUsage继续展示上游整轮积分。客户API Key扣减单独使用errorMetadata.deliveryBilling.billableKiroMeteringUsage：真空回0；异常部分输出按已交付费用/原始费用比例折算，上限原始积分；无价格时按已交付/原始token比例。partialDelivery显式标记防止正常缓存模拟倍率被误判为部分回答。PG增加积分调整rollup维度，Key额度查询加上调整值；原始积分汇总、账号成本展示与历史记录口径不变。旧数据没有显式结算值时沿用原有积分，不自动追溯退款。


## 最终候选验证（最新thinking口径）

- 真正存储环境：计费专项9/9（包含Key积分PG更新、时间窗、删除），Anthropic模块1364通过/0失败/3 ignored，external_pool模块442通过/0失败/7 ignored。CI首次的5个外部池失败全部覆盖通过。
- 冻结debug候选SHA-256：`606248f820b288e88e50772e156d79cb1824b81a9a28e20d690e959d9f724a67`。指定19023原地替换验证，无第二个kiro服务。
- HTTP流式/非流式各5场景：无内容refusal、omitted空thinking全部usage0；实际thinking后refusal output6；abcd后refusal output1；正常保留input/cache/output。真实CLI2.1.280的正常、无输出、thinking、partial四种均收到对应最终usage。refusal退出1保留。
- PG持久化10条逐条核对：4条真正零交付status=error/errorType=empty_response且费用0；thinking/partial计已交付；全部10条原始费用0.01821保留。local fixture附加raw积分0.42不丢断言，外部上游没有Kiro积分。
- 原准入rpm20导致一次恢复试跑429，未记为通过；仅本轮测试临时将rpm关闭，再运行并发2/12混合全部通过，最终rpm20/externalPools false/测试pool0已恢复。临时fake已停止，CLI临时配置已清理。
