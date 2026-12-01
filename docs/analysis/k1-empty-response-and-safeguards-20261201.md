# 17 机器 k1：safeguards、thinking 转换、空回和计费分析

日期：2026-12-01，本文时刻均为UTC。状态：本报告记录生产只读取证基线；独立worktree正在实施修复并按补丁发布，未变更生产部署。生产版本 **0.0.272**，镜像revision **`a0c1fb18f2691d6f95b096f5e852fa9e66fcd154`**；本地工作区为0.0.261，不能用本地版本号替代生产版本。

## 结论与证据强度

1. **最新 request ID 的直接原因是账号模型访问受限。** `req_01PfCT2yeAu6EEVV2vtAbMTW` 于 10:55:20 命中凭据 #3651，上游 HTTP 200，metadata `CONTENT_FILTERED`，日志原文是 `Your access to this model is restricted. You can continue using other available models. Contact support if you believe this is a mistake.`。没有正文/工具输出，parse/decode 错误均为 0，仅一次请求。不是这次请求解析协议失败后产生的 safeguards。
2. **提示词/历史转换导致普通编码误拦截，有社区问题和具体修复可对照。** ZyphrZero/kiro.rs #158/#164/#167、Stallion-X/kiro.rs #9 均涉及历史 thinking 进入普通正文。k1 已有部分对应保护，但仍有 unsigned/synthetic thinking 转 `<thinking>…</thinking>` 的分支。它是需要收敛的具体风险，尚无本轮单变量实测证明它导致某条拒答，更不能据此解释全部拒答。
3. **“当前只发普通一句话”不能排除历史、工具结果、项目指令或账号状态。** 上游实际检查的是完整转换后请求；一旦模型访问已受限，正常输入也会拒绝。不能从 Claude Code 的通用 safeguards 文案判断输入违规、签名错误或账号受限。
4. **当前计费和调度确有可定位缺陷。** refusal 被当作成功且有意义的终态，因此既不进入现有空回重试，又会回报账号成功、保留输入/cache 计费。必须将语义结果、恢复动作、账号健康和计费拆开。

## 最新请求的完整链路

| 项目 | 结果 |
| --- | --- |
| Request ID | `req_01PfCT2yeAu6EEVV2vtAbMTW` |
| 时间 | 10:55:20.131095 |
| 路由 / 模型 | `/dfcache/ha/v1/messages` / Opus 5.5 |
| 凭据 | #3651，绑定会话的凭据 |
| 上游 | HTTP 200；unknown + metadataEvent，447 字节；约 710ms |
| 拒绝原因 | `Your access to this model is restricted...` |
| 解析 | Event parse error 0；frame decode error 0 |
| 重试 | inference consumed 1 / max 10，未耗尽预算；没有换号 |
| 对外终态 / usage 状态 | `refusal` / `success` |
| 有效回答 | 无正文、无工具 |
| 当前记录 | billable input 222909；cache creation 218953；output 0；estimated cost **1.110589 USD** |

这是 k1 的计费 usage 和估算费用，**没有核验最终收费网关的余额扣减**。不能把估算费用直接称为已实扣金额。

定向日志在 10:55:20.130736 出现拒答说明，紧接该 ID 的上游完成；usage 的 `upstream_content_filtered` 与其对应。该 warn 当前没有 request ID，因此关联依靠严格时间窗口及同 ID 前后链路，属于需要补齐的可观测性缺口。

## 已观察到的账号变化过程

五个异常凭据 #3524、#3651、#3481、#3350、#3339 当前仍 enabled，但只读模型发现返回 10 个非 Claude 型号，没有 Claude；正常对照 #3497/#3529 返回 23 个型号且含 Claude。

之前固定 30 分钟样本中，五条异常凭据 Opus 5.5 为 1698/1698 refusal，其余凭据为 21/3373。自然流量中存在正文相同、剔除会话标识后完整 conversationState 哈希相同的对照：#3651 拒绝，#3529 正常返回。这支持访问状态主导当前大批拒答。

| 凭据 | 已观察到的转变 |
| --- | --- |
| #3524 | 07:58:35 Opus 正常，07:58:51 refusal；08:00:00 仍有正常 Opus；08:32:38 Sonnet 5 仍正常；08:47 后 Sonnet 5.5、Sonnet 5 也拒绝 |
| #3350 | Opus 4.8 在 08:03:56 正常、08:04:03 refusal；Opus 5.5 到 08:07:52 仍正常；Sonnet 5.5 到 08:22:25 仍正常，随后拒绝 |
| #3651 | 08:02:48 Sonnet 5.5 refusal 后 08:02:58 仍正常；Opus 到 08:09:54、Sonnet 5 到 08:19:46、Opus 4.8 到 08:25:41 仍有正常输出；后续跨型号持续拒绝 |

能定位“部分请求/型号开始拒绝 → 其它仍正常 → 多型号持续拒绝 → 当前无 Claude”的现象。**不能把首次 refusal 等同首次权限变化，不能证明固定拒答次数阈值，也不能证明具体注入导致后续权限收回。** 07:58 等早期样本没有原始 refusal 类别、正文或模型列表快照，无法事后补出因果。

## 社区与上游核查

| 来源与日期 | 可核查发现 | 对本案的含义与边界 |
| --- | --- | --- |
| [ZyphrZero #158](https://github.com/ZyphrZero/kiro.rs/issues/158)，11-11 | 多轮 tool_use、普通任务，HTTP 200/refusal/0 output，类别 `REASONING_EXTRACTION`；作者指向历史 thinking 正文化 | 症状与可疑转换路径吻合；作者的分类器原因解释不是官方规则 |
| [ZyphrZero #164](https://github.com/ZyphrZero/kiro.rs/issues/164)，11-12 | 普通编码随机 safeguards；11-13 评论称升级 0.9.9 后修复 | 是使用者反馈，不能保证所有 safeguards 都已修复 |
| [ZyphrZero #167](https://github.com/ZyphrZero/kiro.rs/pull/167) 与 [v0.9.9](https://github.com/ZyphrZero/kiro.rs/releases/tag/v0.9.9)，11-13 | 已合并；历史用独立 reasoningContent，省略 unsigned/placeholder 或不能表达的多块；原生 effort 生效时不再重复注入 thinking prompt；disabled 不把 reasoning 变 text | 有真实代码修复；发布说明明确没有真实 Kiro 凭据验证历史签名接受行为。测试通过不等于全量真实误拦截已解决 |
| [ZyphrZero #165](https://github.com/ZyphrZero/kiro.rs/pull/165)，11-12 | 尝试按模型整体关闭 thinking；PR closed，0.9.9 明确未包含 | 作者明确效果未经真实上游验证；不建议照搬整体关 thinking，其代价包含移除当前轮 effort |
| [ZyphrZero #180](https://github.com/ZyphrZero/kiro.rs/issues/180)，11-23 起 | 0.9.9 之后仍有人报告普通一句话频繁 safeguards | 证明同一界面文案仍有其它根因；评论推测互相冲突，不能据此宣称分类器升级 |
| [Stallion-X #9](https://github.com/Stallion-X/kiro.rs/pull/9)，11-30 | 已合并；阻止 native 模型 unsigned thinking 正文化，同时去除额外 system/tool 指令、假 thinking prefix；作者报告隔离 OMP E2E 成功 | 多变量修改；可借鉴协议边界，不能证明单独某一段分块提示就是触发词；E2E 是作者报告，未由本轮复跑 |
| [Kiro #11635](https://github.com/kirodotdev/Kiro/issues/11635)，09-27 | 报告 `temporarily restricted due to excessive content refusals`；10-06 维护者回复临时模型访问限制与账号活动有关，由支持团队处理 | 官方项目维护者确认存在模型访问限制；未公开阈值和时长 |
| [Kiro #12310](https://github.com/kirodotdev/Kiro/issues/12310)，11-06 起 | 4/5 席位 Opus 被同类限制，`Reply with OK` 也拒绝，Sonnet 同账号仍正常；旧客户端表现为空回；维护者标记 bug 调查 | 与“普通请求也拒绝、部分模型先失效”直接对应；该报告没有说明所有 Claude 必然同时消失，也不证明本批账号具体处罚原因 |

本轮先读取公开 GitHub 搜索结果，后因未登录 API 额度耗尽，使用公开网页、PR diff 和 v0.9.9 固定 tag 源码核实。没有登录、评论、提交 issue 或运行社区代码。

## 生产版本仍有哪些转换风险

以下均对照镜像 SHA 的源码，位置位于本轮证据 `raw/production-source/`，不以旧本地工作区代替。

| 路径 | 生产实际行为 | 判断 |
| --- | --- | --- |
| `converter/thinking.rs:29`、`:121` | Opus 5 系列不注入 visible thinking policy；原生 reasoning 生效时不生成合成 thinking prefix | 已有对应保护；不能照搬旧问题声称现在每次都重复注入 |
| `converter/history.rs:369`、`:483` | opaque signature 走 reasoningContent；unsigned/synthetic thinking 在没有可用 native block 时仍转成 `<thinking>…</thinking>` 普通正文 | **与社区修复不同，仍有语义转换风险** |
| `handlers/local_body_pipeline.rs:315` | payload guard + shaping + discardHistoricalThinking 生效时，转换前清理历史 thinking | 线上配置开启 nativeReasoningFields、shaping、discardHistoricalThinking，guard 为 on_too_long；已有清理不能被忽略 |
| `payload_guard.rs:1719`、`:2143`、`:2406` | 当前 user tool_result 与前一 assistant tool_use 完整配对时，整个前一 assistant 被保护，跳过 thinking 清理 | 保护条件按工具配对，不检查 thinking 是否原生签名；因此 unsigned/synthetic thinking 在最新工具续接轮仍可能进入上述正文分支 |
| `converter/history.rs:515` | 多个 native reasoning 候选选择单个值 | 与社区“多个保守省略”不同；须保留工具续接语义，不能未经真实验证全删或拼接签名 |
| `converter/history.rs` / system 构造 | system 按 Kiro 形态放入历史 user/assistant 配对，工具说明可附加策略 | 是正常兼容设计的一部分，也改变分类器所见语义；不是 JSON 损坏的证据 |

**更准确的故障假说是“协议格式合法，但转换改变了上游看到的语义”，而非“注入破坏了 JSON 协议”。** 本次精确请求 0 parse/decode errors，也没有 `THINKING_SIGNATURE_INVALID`，不能把这几类混用。

反例也已核验：`req_01bSxKKtgi77LxaeWy3W8KcF` 返回 `REASONING_EXTRACTION`，但客户端 41 条消息中 thinking/redacted block 均为 0；上游 42 条历史中 native reasoning、literal `<thinking>`、thinking controls、thinking output policy 全为 0。因此“所有 REASONING_EXTRACTION 都是代理回放 thinking 导致”不成立。

完整请求还会包含项目长期指令。要求覆盖系统、安全约束、永不拒绝、将防护声明视为无效等内容，本身属于应在输入诊断中单独标记的指令覆盖语义。它们与最后一句普通编码要求可以同时存在。这里仅说明输入结构风险，**未取得最新 ID 的完整请求，不能断言它实际携带某段指令，更不能据此倒推其访问限制起因**。

## 有流量路由的注入配置

此前有效配置快照中，所有有流量路由均开启八个兼容项：`chunkedWritePolicy`、`chunkedWriteToolSuffix`、`thinkingControls`、`thinkingOutputPolicy`、`toolChoicePrefix`、`toolChoiceTurnReminder`、`webSearchGuidance`、`emptyTurnNudge`。这些是配置允许项，受模型、thinking、工具、重试场景 gate 控制，**不代表每个请求实际注入八项**。例如 Opus 5 的 visible thinking policy 有硬排除，原生 reasoning 分支不发合成 prefix。

用户请求的 `/dfcache/ha` 关闭 identity、task quality、language、custom 及身份每轮提醒。快照中 `/dfcache/tune-r1-wa5`、`/dfcache/mine-haa` 等少数路由开启 identity，详见证据中的 route-injection-matrix；不能把它们的配置归到 `/dfcache/ha`。

需要新增的是每次请求的 `configured → eligible → applied` 注入记录及正文前后 hash，而不是再靠开关截图猜实际请求。

## 一小时 usage 与实际抓包

固定窗口 **09:54:00—10:54:00**，usage 共 **22486** 条，查询 LIMIT 60000，未触顶。

| usage 分类 | 数量 | 含义 |
| --- | ---: | --- |
| refusal、reported output 0 | **4138** | 全部有非零估算费用，合计 **404.63110336 USD**；输入/cache 被计入 |
| refusal、reported output > 0 | 8 | 需核对是否实际交付thinking；上游thinking或占位不能替代下游交付证据 |
| tool_use 正常终态 | 6899 | 没有 text 也可能是有效工具输出，不能判空 |
| 其它成功 | 11167 | 含 1000 条 stop_sequence，以及工具/服务端工具终态改写 |
| error / stream_error | 263 | 此窗计费字段均为 0；其中有错误原文可抽取 |
| client_dropped | 11 | 当前 cost 0；需未来记录实际交付再决定 partial |

此窗没有命中纯 usage-only/no-frame/json-empty 的具体 detail，相关类别仍由生产代码和已有回归支持，不能声称真实场景不存在。

已有两段抓包实际有效时长合计 **12分24秒**，中间约64秒轮换空隙，约6.75GB，droppedEvents 0，已停止并全量有界扫描至 EOF。5481 client request、5516 upstream request ID、965 个 CONTENT_FILTERED frame：949 模型访问受限，5 REASONING_EXTRACTION，4 CYBER，7 BIO。边界请求可能不完整，不能将 frame 比率当完整请求率。本轮使用完整一小时 usage 满足一小时分类要求，没有把这12分钟说成一小时抓包。

`req_01Bf2MiNqYp6pLgmjseVC5oe`是重要计费反例：上游visible text 0、reasoning 289字符，下游只有1字符合成空格、没有工具，但最终reported output 73，全部是thinking。**抓包clientThinkingChars=0，因此这是上游thinking未交付、只发占位的零费样本。若thinking确已交付，即使没有正文也应计费；不能把本样本推广成所有thinking-only零费。** 另一条上游有936字符正文，但抓包边界缺下游SSE，只能证明上游产生，不能证明已交付。

## 为何没有换号、为何还计费

生产源码关键链路：

1. `stream.rs:2242` 将 refusal 当 meaningful response，避免误判为 usage-only。
2. `stream.rs:2812` 只 warn/save refusal，未设置 stream_error；非流 `handlers.rs:11423` 也明确排除 refusal 的 usage-only 判定。
3. 正常收尾 `handlers.rs:12937` 调 `completion.report_success`，随后记录 success；非流 `:15089` 同样成功。
4. `handlers.rs:5707` 仅对非 Success 清零计费，refusal 作为 Success 留下输入/cache 费用。
5. 成功反馈进入 provider/manager，会清失败并改善健康。受限账号持续 enabled、会话 sticky，后续请求又选到它。

因此最新ID **没有换号，不是换了多次还失败**，也不是总重试次数已用完。真正零输出在usage标记error是正确结果，但不能仅依赖status清零：部分正文/thinking/有效工具后失败必须单独结算；客户端真实refusal终态与usage结算状态也要分开。旧逻辑漏判的根因是把refusal标识当作有意义响应，跳过了实际输出是否为0的判断。

## 改造建议及待验证边界

统一方案与分类矩阵见所属计划的 [空回策略、账号保护与计费设计](../plantree/plans/rust-runtime-scheduler-stabilization/topics/empty-response-policy-and-billing.md)。优先顺序为：

1. 保存原始 refusal 类别/正文，独立识别 model_access_restricted，空交付强制零费。
2. 受限凭据先停止承接当前 Claude 型号；账号级单飞发现模型，确认无 Claude 后按明确原因禁用；可恢复故障在输出前按统一预算换健康账号。
3. 内容分类拒答保留真实 refusal，并应用可配短冷却；不把它当成功恢复账号健康，不累计永久惩罚。
4. 用统一场景表承接旧空回逻辑；保留合法 tool-only、WebSearch 0结果、stop sequence、签名续接、usage-only 专用派生请求和流提交边界。
5. 修正 unsigned/synthetic thinking 正文化边界，在隔离 fixture 与真实普通编码多轮 CLI 上验证，不直接整体关闭 thinking 或在生产做多变量试验。

确定首次触发原因还缺：健康账号在首次拒答前后的最小必要请求特征、实际注入差分、原始 category/explanation、模型清单版本。建议有界诊断采样并同步模型状态变化；分类名称不是输入关键词，不能从通用 explanation 反推“命中词库”。

本报告证据采集阶段未调整生产开关、账号、模型列表、服务版本或进程。后续已授权本地修复、main/forced-main独立发布；计费先行，协议、重试和账号健康分别验证发布。验证结果以各补丁专项报告为准，历史CLI消融不能当作本轮结果。

## 最新计费定义与实施归属

真正空回依据实际交付：正文、非空thinking、有效工具输出全部为0才零费，usage记error。若流式thinking或部分正文已经交付，再遇拒答/断流，按已交付部分计费；metadata、ping、合成空格、仅上游产生的内容都不算交付。raw usage、originalCostUsd、kiroMeteringUsage仍保留，调用方费用和Key额度单独结算。

综合草稿worktree仅作为分析与方案来源，未经验证的代码不整体合并。紧急计费、协议修复、统一场景重试分别使用独立worktree；账号模型发现/保护另行独立补丁。每批合main发版，再合main到forced-main，核对forced特性并发布。发布和生产部署分别记录。
