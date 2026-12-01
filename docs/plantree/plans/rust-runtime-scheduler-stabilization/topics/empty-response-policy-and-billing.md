# 空回分类、统一恢复策略、账号保护与计费

Role: k1 生产 safeguards/空回调查后的行为设计与验收契约

Status: `execute-ready / implementing in isolated worktree`

As of: 2026-12-01；生产 0.0.272 / `a0c1fb18f2691d6f95b096f5e852fa9e66fcd154`

Authority: 用户明确的计费不变量与场景化配置需求优先；本文默认次数和资源阈值为建议参数，尚未写入配置或代码。

Related: [生产与社区证据](../../../../analysis/k1-empty-response-and-safeguards-20261201.md)、[调度目标契约](../decisions/001-local-external-scheduler-target-contract.md)、[thinking 协议边界](thinking-signature-protocol-safety.md)、[持续验证](sustained-scheduling-validation.md)

## 用户要求形成的硬约束

- 正文、thinking、有效工具等实际交付全部为0的真正空回全部零费，不能因允许空回、HTTP 200、metadata有usage或原始上游消耗非零而收费。
- 已交付部分正文、thinking或有效工具后发生拒答、空回、断流，按实际交付部分计费；不能把原本存在的部分输出当成零费，也不能计整轮预计输出。
- 提供一个空回策略主开关及场景表，选择允许空回、恢复重试或显式失败；显示重试次数、耗尽动作及不能重试的原因。
- 旧空回特殊场景进入统一模型，保留真实语义，不以兼容层长期叠加重复配置。
- 保存拒答具体原文及分类；账号级保护默认30秒，可配置；明确受限账号须拉模型，确认无 Claude 则禁用，避免并发查询风暴。

## 一个分类入口，四个独立结果

```mermaid
flowchart TD
    A[上游事件与错误原文] --> B[保留原始原因与过滤后输出]
    B --> C[按有效交付分类 outcome]
    C --> D[场景策略与剩余预算]
    C --> E[账号冷却与模型状态]
    C --> F[零费 / 部分 / 正常结算]
    D --> G{已交付可重放的边界是否关闭}
    G -->|允许恢复| H[释放当前容量并选健康候选]
    G -->|已输出或终态| I[保留真实终态并完成]
```

推荐逻辑对象：`Outcome { reason, originalStop, rawDiagnostics, generated, filtered, delivered, protocolState }`；随后独立计算 `RecoveryDecision`、`HealthDisposition`、`BillingDisposition`。不再用 `status == Success` 同时决定这三件事。

输出事实至少区分：

| 维度 | 示例与用途 |
| --- | --- |
| generated | 上游 text/reasoning/tool 的实际产生量，保留原始成本诊断 |
| filtered | tool gate、stop sequence、channel cleaner、structured output 后剩余内容 |
| delivered | 已向下游成功写出的语义内容和类型；未能写出的缓冲内容不能收费 |
| protocolState | headers/message_start/thinking/tool delta 是否已发出，是否仍能合法恢复；不等同有效回答 |

ping、metadata、合成空格、签名本身、被过滤文本、不完整且不可执行的工具参数不属于实际语义交付。合法 `{}` 工具参数、合法server tool结果、WebSearch 0结果不因没有普通文本而成为空回。按最新明确口径，实际发出的非空thinking也是可计费输出；thinking被omitted且只发合成空格仍是真正空回。是否已有协议输出与能否重试独立判断。

## 推荐默认场景矩阵

`maxRetries` 统一表示**额外发送次数**，0 表示仅首发，2 表示最多3次含首发。所有次数还受逻辑请求总 attempt budget、deadline、取消状态和协议边界约束；不能层层相乘。

| 场景 | 默认动作 / 额外次数 | 耗尽动作 | 账号处理 | 无有效交付计费 |
| --- | --- | --- | --- | --- |
| 明确模型访问受限，包括 CONTENT_FILTERED 下的 access restricted | retry / 2，换其它合格凭据 | error，可显式配置允许空回 | 立即排除当前型号；短保护；合并模型发现 | 0 |
| 明确内容分类拒答 REASONING_EXTRACTION/CYBER/BIO 等 | return_empty / 0，保留 refusal | 同原终态 | 可配30秒账号保护；记录内容相关统计，不记成功 | 0 |
| 无类别且无明确说明的 CONTENT_FILTERED | return_empty / 0，标记 unknown_refusal | 同原终态 | 短保护与诊断采样，不直接当模型清空 | 0 |
| 只有 usage/context/metadata，无 assistant/reasoning/tool | retry / 1 | error，可选允许空回 | 复用旧 usage-only 专用恢复及保护 | 0 |
| 完全无 frame / JSON 空 body / 不完整 body | retry / 2 | error | 暂态失败，换健康候选 | 0 |
| 有空白 frame/heartbeat，随后正文 | 继续读取；不是终态空回 | 正常完成 | 正常处理 | 有效回答按正常计费 |
| COMPLETED 但无有效内容 | retry / 1；有明确客户端停止意图则不重试 | error 或显式允许空回 | 按原因统计 | 0 |
| 缺 trusted completion、读失败、超时，未发有效内容 | retry / 2，且协议仍允许 | error | 暂态降权/冷却 | 0 |
| 实际交付thinking-only后正常停止或max_tokens | 已有输出，不进入空回重试 / 0 | 保留真实stop | 独立记录输出类型 | 按正常完整输出规则 |
| 仅上游thinking，被omitted后没有其它交付 | 依真实终态场景处理 | error或显式允许空回 | 原因单列 | 0 |
| 不完整 tool buffer，尚无交付 | retry / 1，且工具块未对外提交 | error | 协议诊断 | 0 |
| 有效内容被 tool_choice none / structured gate / cleaner 全部移除 | error / 0，记录具体过滤器；明确允许时可 return_empty | 配置决定 | 不一律惩罚账号 | 0 |
| 请求方 stop_sequence 在首正文前命中 | return_empty / 0，保持 stop_sequence | 同原终态 | 无健康惩罚 | 0 |
| 合法 tool-only、server tool/code execution、WebSearch 0结果 | 不进入空回恢复 | 正常 | 正常 | 按有效输出计费 |
| 已交付部分正文、thinking或有效工具，之后任意拒答/断流 | 不重放整个请求 / 0 | 真实失败/拒答终态 | 依原原因处理 | 按已交付部分 |
| 客户端取消/断连 | 停止 / 0 | cancelled | 不惩罚账号 | 未交付0；已交付部分按规则 |
| 400 malformed/schema/tool 配对错误、输入过长 | 明确错误 / 0，已有专用协议修复除外 | 原错误 | 不因输入错误禁用账号 | 0 |
| 429/过载/临时不可用、配额耗尽、403鉴权失败 | 进入已有对应恢复分类并共享总预算 | 原分类错误 | 按限流、额度、刷新或鉴权原因处理 | 0 |

明确内容分类拒答不通过换账号或模型反复发送同一输入来恢复；需要修的是转换语义与错误呈现。模型访问失效、传输失败、纯空回恢复属于不同场景。主界面必须能看出二者差别，不能把它们都命名为“安全拒答重试”。

## 统一配置与旧配置收敛

以下为**提议结构**，当前服务尚不支持：

```json
{
  "emptyResponsePolicy": {
    "enabled": true,
    "maxRecoveryRetries": 2,
    "scenarios": {
      "model_access_restricted": {
        "action": "retry",
        "maxRetries": 2,
        "onExhausted": "error"
      },
      "usage_only": {
        "action": "retry",
        "maxRetries": 1,
        "onExhausted": "error"
      },
      "content_refusal": {
        "action": "return_empty",
        "maxRetries": 0,
        "onExhausted": "return_empty"
      }
    },
    "accountProtection": {
      "enabled": true,
      "cooldownSeconds": 30
    }
  }
}
```

总开关只控制自动恢复，关闭不取消零费不变量，也不能恢复旧的空成功收费。`return_empty`保留真实refusal/stop_details/stop_reason，usage记录真正零输出为error；未解释的EOF不假造成功回答。普通未列场景默认显式错误，不静默扩大允许空回范围。

Admin 采用一个主卡片和场景表：原因、动作、额外次数、耗尽行为、冷却、近期样本和实际生效值。配置值受协议限制时显示 `blockedBy`，不表面开启实际无效。全局默认＋现有路径策略覆盖沿用一次请求快照，不新加并行优先级体系。

旧 usage-only cap、stream pre-output cap、global attempt cap、empty-turn switch、backoff 都映射进场景表和共享预算。迁移时按生产旧字段计算 effective policy，记录迁移前后矩阵并逐场景确认；不能把旧10次直接解释成新额外10次。废弃字段不再成为第二套运行时权威。默认次数是本设计建议，不是已经部署的值。

## 账号冷却、拒答次数与模型发现

30秒冷却是保护退避，**不是上游解除限制时长**。冷却必须硬排除当前账号，不能被“没有健康候选时全部放行”的软降级绕过；不在原请求中等待同一账号30秒后继续重复。受限请求释放 lease 后换健康候选，调度继续遵守本地/外部 route 边界，不能无视 direct/external-only 契约。

拒答总次数不能无限累加并永久降权：内容相关拒答不等于账号可用性差，同一输入并发重发还会放大计数。保留 raw count 供观察，调度只使用有界时间窗/衰减比率；按 logical request 去重，同一 body hash 短时重复单列。模型访问受限直接影响资格，无需等计满N次；未知内容拒答不回报成功、不清零既有失败，也不直接永久禁用。

模型发现流程：

1. 明确访问受限时，立即在本地排除 credential+requestedModel，短保护，并触发异步 singleflight。
2. 同账号进程内共用任务；多实例使用 Redis TTL 锁及结果版本，失败时仍有本地限制。建议全局并发2、每分钟30次、队列64、超时10秒、同账号最小间隔60秒，均需可观测和可配置。
3. 使用**成功返回且经过结构校验的完整模型列表**：仍有其它 Claude，仅撤下不可用型号；无 Claude，按用户要求禁用账号并记录 `NoClaudeModels`、来源和快照。
4. timeout、429、鉴权失败、解析失败、未知/null结果不能当作空列表禁用。不能让 `supportedModels=[]` 被既有“空值等于不限制”语义重新放行。
5. apply 用 credential generation/revision CAS，防止旧任务覆盖删除重导、手动恢复或新快照；有界缓存与负缓存避免请求风暴，热路径不逐次同步查模型。

这里“无 Claude 禁用整个账号”意味着该账号剩余非 Claude 模型也停止使用，是用户提出的产品规则。保留禁用原因和人工/受控后台复核入口；不声称30秒后自动恢复。

无法在健康候选耗尽时保证请求成功；能保证的是不重复撞已知失效凭据、正常池不被拖累、失败有明确原因且空交付不收费。

## 计费结算

| BillingDisposition | 触发 | 对外可计费用量 |
| --- | --- | --- |
| zero | 正文/thinking/有效工具全部没有实际交付 | input/cache/output全0，estimated cost 0，usage status=error；原始usage、original cost和上游积分保留 |
| partial | 已交付部分正文/thinking/有效工具后异常终止 | 按实际交付内容估算output；异常部分结算input/cache为0，避免失败上下文全额收费 |
| normal | 完整正文、已交付thinking或合法工具回合 | 现有正常价格、cache策略与usage合同 |

partial的input/cache为0用于满足“按已经返回内容收费”，不能沿用整轮cache费用。拒答说明、合成占位、未交付的内部reasoning不能充当实际输出；已经发出的非空thinking按交付统计收费。

必须覆盖：

- message_start 在结算前发 provisional 0，最终只发一次权威 settlement，不能先把整轮输入计费交给下游后再依赖本地归零。
- raw upstream / reported / billable 三套值明确分离；失败尝试的消耗只进入原始成本诊断，不叠进客户账单。
- zeroUsageRepair、成本下限、倍率、cache改写不得把 zero 恢复为 full；partial 不得重建原始整轮输入。
- 流式、非流式、本地和外部池共用结算规则；重试后成功只结算最终有效交付一次。
- 外部收费网关对末尾 usage、SSE error 和 partial 的行为需联调确认。仅修改 kiro usage DB 不能保证别的网关退款；本轮没有核验实际扣款。
- 本地“已交付”以成功写入下游为可观测边界，不能证明客户端已阅读；持久化该定义。

## 必须保留并改造的特殊判断

| 旧行为 | 统一模型中的保留要求 |
| --- | --- |
| refusal 被视作 meaningful，清掉未完成tool buffer | 保留 refusal终态和不伪造工具参数；改为独立拒答 outcome，不能继续 success health/full billing |
| usage-only 派生请求清 native reasoning/policy、可能 fresh ID+nudge | 仅归 usage_only 场景，继续受原开关与guard约束；不套到所有拒答 |
| 15s hold 到时 message_start+ping，retry plan被丢弃 | 拆开传输提交与有效交付；任何恢复不能再次发 message_start、破坏block序号或签名；不能单删保护 |
| 空白/heartbeat先到，正文后到 | 不提前判空；保留正常长推理和慢流 |
| COMPLETED 无正文失败；可信 metadata/工具可弥补无COMPLETED | 按真实 completion 与有效内容交叉判定，不要求固定一种事件序列 |
| thinking-only补空格 | 占位仅为协议用途，明确synthetic，不作为输出收费或部分回答证据 |
| 工具gate、code execution、structured output、stop sequence | 分类在最终过滤后决定交付，同时保留原始生成原因 |
| 空参工具 `{}`、WebSearch0结果 | 保留合法结果；不能被“空字符串/空数组”通用判定误伤 |
| native signed/redacted thinking与工具续接 | 保留原始有效签名；unsigned/synthetic不伪装成上游原生签名或正文；不得跨块拼接签名 |
| client drop、capacity/queue、lease | 取消立即停止；归还一次且幂等；内容错误不泄漏容量、重试不无限等待 |

## 诊断与错误指纹

每次 attempt 保存：上游状态、event type、原始 stopReason、category、explanation、原始有界正文（建议2—8KB），normalized reason、分类器版本、request/attempt/credential/model、config版本、实际注入列表、body hash、生成/过滤/交付摘要、动作及blockedBy、健康变化、billable结算来源。

保存 refused body 的完整业务请求不是默认行为：建议按原因有界采样、独立TTL/容量、必要脱敏与访问控制。保留原文是为了判定，不把所有大请求重新写进usage。类别名和通用拒答说明不是触发关键词；候选关键词要由同类样本离线复核、做误报对照，不能把 thinking/security 等普通词直接全局过滤。

17类可机读指纹已在本轮证据 `docs/analysis/evidence/k1-safeguards-20261201/error-fingerprints.json`，明确标记生产usage、抓包、日志或仅源码支持。错误原因判定优先级为：结构化模型访问限制 → 明确内容拒答 → 模型/鉴权/配额/限流 → 传输与空回；是否真正空回先看实际输出事实，不能用任意错误标识代替输出统计，也不能用包含`restricted`的任意字符串或HTTP 200/403单独禁用账号。

## 实施拆分与验收

1. 诊断字段与Outcome/BillingDisposition，先固定空回零费和partial账单；更新usage/UI，但不扩大恢复。
2. model_access_restricted分类、短保护、模型发现singleflight/CAS、明确无Claude禁用；输出前健康候选恢复。
3. 统一场景配置接管旧空回分支，旧字段迁移、预算共享、耗尽动作和路由覆盖可解释。
4. thinking历史语义修复及隔离真实验证；保留当前轮原生effort，不默认全关thinking。
5. 按场景灰度并观察零费、恢复率、重复输出、账号限制和发现队列；回滚自动恢复时仍保留零费与诊断。

必须复用/更新现有回归：`completed_without_content_is_an_empty_turn_not_a_success`、`blank_frames_before_text_are_not_an_empty_turn`、`heartbeats_then_text_stream_is_not_an_empty_turn`、`hold_expired_empty_turn_message_start_carries_no_usage`、`hold_expired_normal_turn_keeps_final_usage`、`usage_only_retries_up_to_dedicated_attempt_cap`、`empty_turn_cooldown_follows_global_switch`、`usage_only_failure_is_captured_for_replay`、`handler_empty_tool_then_read_error_retries_before_output_for_five_rounds`、`non_stream_content_filter_refusal_is_not_usage_only`。名称不是合同，以新断言中的场景及终态为准。

新增有效验收包括：

- 同一空回场景逐项测 return_empty/retry/error 与耗尽行为，开关关闭仍零费；source-only场景用真实event fixture，不伪称生产复现。
- 首发访问受限、另一个健康凭据成功；排除原账号、总预算准确、无候选明确失败。
- 同账号100并发拒绝只触发一次discover；跨实例同样受限；timeout/null不误禁用，旧generation结果不覆盖新状态。
- 默认30秒保护严格排除；内容拒答不成功恢复、不永久累计降权；同输入burst去重。
- thinking实际交付即计费；thinking被omitted且只发空格仍零费；上游已产生但未交付零费；部分正文/thinking/有效工具后异常仅部分账单；失败attempt不叠费。
- message_start前、hold到期后、thinking/signature已发、tool delta已发各边界均不重复起始事件或整轮重放。
- stop_sequence首字前、tool_choice none、structured输出、清洗、合法空参工具、WebSearch0结果、code execution全部覆盖。
- 真实Claude Code普通编码，多轮工具、thinking、签名与usage；依据 `kiro-claude-cli-validation` 做协议验收，依据 `kiro-load-chaos-validation` 做隔离调度/取消/Redis故障及持续负载验收，不对生产压测。

仍需持续核验：首次权限收回的上游真实触发条件，partial token估算与最终收费网关联调口径，以及网络断连后客户端实际消费的不可观测边界。不能用静态分析声称这些问题已解决。


## 2026-12-01 实施基线和具体修改方案

- 授权：独立worktree修复、合main并发布，再将main合入forced-main、核对差异后发布。计费紧急补丁优先，其余按独立补丁顺序发布；用户已授权子代理监控失败、修复并继续发布。基线为远端main `ff4525f4`（0.0.273），生产0.0.272仅作为证据来源；主工作区已有UI修改不带入。
- 证据集：`docs/analysis/evidence/k1-safeguards-20261201/`；4138条零输出refusal、多分类抓包、无thinking仍REASONING_EXTRACTION反例、同正文不同账号对照和社区修复分别使用，不以单条报错概括所有根因。
- 协议修正：unsigned/synthetic thinking不转assistant普通正文；原生签名按既有单union与工具续接合同保留；不整体关闭当前轮reasoning。保留结构化refusal细节并区分模型访问限制。
- 计费修正：增加可复用的过滤后语义交付统计与结算；text/thinking需要实际交付的非空语义内容，工具需要完整合法生命周期；metadata/ping/占位不构成输出。无交付一律0，异常partial仅按交付output结算，正常完整回答保留现有input/cache。SSE初始usage为provisional0，最终usage权威；失败attempt不收费；本地/外部流式及非流都核对。
- 配置收敛：统一typed场景策略，动作retry/return_empty/error、额外次数、forceDifferentCredential、耗尽动作；迁移既有配置为effective默认，已有普通读流/限流/签名专用判断保留。内容分类拒答不通过账号/模型轮换规避，权限/传输故障与其分开。
- 强制换号：逻辑请求持有硬排除集合，先排除再做catalog/health/fast/priority/sticky选择；必须允许剩余较低fast/priority候选接管；不放开型号/路由/额度/并发限制，无候选有界失败，共享总budget不抬高。
- 验收：按场景fixture、stream/nonstream、partial、hold/提交边界、fast5→fast0、priority、sticky、单账号、预算、取消、原tool/thinking特殊场景；运行Rust/UI检查及隔离CLI/负载适用项，保留真实凭据不可用时的明确验证限制。

## 最新结算与发布约束

最新口径覆盖此前“thinking-only零费”的草案：先看过滤后的实际输出事实，再判原因。原始上游tokens、费用、积分不能因为调用方零费而抹除。Key费用/积分额度也按调用方结算口径，不能因保留raw积分继续扣客户额度。部分异常输出的积分按已交付成本占原始成本的有界比例折算，无价格时用原始token比例；原始积分仍供账号成本统计。

交付分成四个补丁，各自独立worktree：

1. 紧急计费：过滤后正文/thinking/有效工具统计，零输出error、客户端零费，partial结算与raw诊断分离；先完成并发布。
2. 协议修复：历史unsigned/synthetic thinking不正文化，保留native opaque/redacted reasoning、当前轮effort与工具续接；独立发布。
3. 场景策略：统一开关、动作、额外次数、强制换号、共享预算与协议边界；独立发布。
4. 账号健康：30秒可配保护、原文与有界计数、模型发现单飞/跨实例锁/CAS，确认无Claude禁用；依其独立验证单独发布。

每个补丁先合main再发布；main合forced-main后核对forced映射、identity过滤、summary/interleaved thinking、resolved upstream model与强制排除边界，完成对应forced发布。只有镜像workflow成功并核验目标tag/revision才能记为已发布；生产部署另外记录。主工作区既有UI修改不得混入。
