# 本地 Kiro 空回恢复策略

Role: 空回恢复专项执行方案；计费口径由独立紧急补丁负责
Status: Implemented，聚焦验证完成；等待远端全量与发布，2026-12-02
Baseline: `e1a29f7f` / `v0.0.274`

## 目标与边界

先统计整条响应实际输出；已交付的非空正文、thinking、redacted thinking、有效工具和结果都不是完全空回。标识用于分类原因，不能代替输出判断。流式已提交任何协议字节（包括静默保留窗口到期的 message_start/ping）后禁止整轮重放。非流式尚未交付时可以有界重发，但本专项不改变计费结算。

本次把现有 usage-only、零帧、空/截断 JSON、缺少完成信号、工具参数不完整、读取失败、idle/首输出超时及模型资格故障收敛为 `emptyResponsePolicy`。一个主开关，逐场景选择 `retry` / `return_empty` / `error`，可配置额外重试次数、强制换号与次数耗尽动作。额外次数 0 表示仅首发，2 表示最多三次；仍受请求共享发送预算、截止时间、首输出静默保留窗口约束，不把多层次数相乘。

旧配置没有新字段时，一次性把旧首输出前开关/次数/场景开关迁移为完整显式场景规则并持久化；此后空回只读新策略。主开关关闭时禁止空回恢复，不回退旧控件。管理界面显示实际动作、额外次数、强制换号和请求预算/提交/模型路由等限制。旧通用状态/协议错误控件只控制未归类为空回的故障。`return_empty` 仅接受整轮没有实际输出的响应；协议错误且已有输出保持原错误，不能丢弃输出伪装空回。下游空回零费、usage 原始用量/费用/积分保留，由计费专项保障。

## 分类与默认动作

| 场景 | 默认动作 | 默认换号 | 特殊约束 |
| --- | --- | --- | --- |
| usage_only | retry，旧专用次数 | 是 | 保留原续写 nudge/新会话标识派生，只用于此场景 |
| no_frames / empty_body / incomplete_body | retry，旧普通次数 | 是 | 不改变 JSON/解码诊断 |
| missing_completion（流式） / incomplete_tool | retry，旧普通次数 | 是 | 保留完整 `{}` 工具、tool-only、COMPLETED、stop_sequence 与可信侧信道判断 |
| read_error / idle_timeout / first_output_timeout | retry，旧开关只在首次迁移时转换 | 是 | 仅首输出前，已输出禁止重放 |
| model_access_restricted | 新配置 retry，最多额外 1 次；迁移旧总开关/状态恢复关闭时为 error | 是 | 必须精确匹配上游资格说明，不能靠任意 restricted 子串 |
| content_refusal | return_empty，保留 refusal | 否 | 内容分类终态禁止跨账号/模型反复尝试；仍保留原文供诊断 |
| non_stream_missing_completion | error | 否 | 保留非流式unknown/缺少可信完成信号的旧fail-closed；显式配置后才有界恢复 |
| filtered_output | error | 是 | 过滤后零输出才能判空；不能由拒答标识先判 |

## 调度硬约束

强制换号把失败账号写入请求共享预算的硬排除集合，provider 将其与路由排除集合合并；manager 在模型、健康、fast、priority、sticky 选择之前过滤。所有健康候选都劣化时的软降级回退也不能重新放行硬排除账号。低 fast/下一优先级可以接管，但仍须满足 resolved upstream model、route、RPM、额度与并发限制；无候选有界失败。forced-main 保留其强制模型/身份/summary/interleaved过滤，按最终 resolved upstream model 验证。

## 验证与发布

用单元测试验证 policy 校验/额外次数语义/主开关关闭不回退、资格精确指纹、内容拒答禁止 retry、强制排除高 fast/priority 和 sticky 账号、无候选终止；运行现有流式/非流式特殊场景回归和 UI 构建。所有 Cargo 经 scoped wrapper；运行时复用项目专属 19023，先等计费发布代理完成。发布前 rebase 最终 main，由发布代理独立合并/发版，再同步 forced-main。

## 分拆与风险

账号级默认 30s 保护、完整模型目录发现后无 Claude 自动禁用，需要单飞/跨实例锁、查询并发上限、超时负缓存、generation CAS。旧 `spawn_model_rejection_account_refresh` 只更新额度与订阅且仅进程内去重，不能假称满足。该发现/禁用工作单独列为后续账号健康修复，不能用空列表/请求失败误禁账号。内容拒答原始正文采集也不应触发未经审查的关键词规则。

## 实现进度

- 已完成基线审计：已有请求硬排除先于 fast/priority，已有共享发送预算与 commit 屏障可复用。
- 已实现：typed 配置、Admin 校验/持久化、管理 UI、首输出前场景规则、强制换号、模型访问资格精确指纹、原始拒答 metadata 保存、非流式原始 usage/metering 保留。
- 已验证：scoped Cargo 聚焦 158 项全部通过（空回配置/HTTP矩阵8、资格指纹1、旧协议配置1、stream146、usage-only次数1、postcommit禁止重放1）；管理 UI `npm run build` 通过；`git diff --check` 通过。零JSON体的流式原因曾被误归no_frames，已修正为empty_body并复验矩阵通过。
- 编译 wrapper 已清理本批 target（约2.7GiB）与预留；遵循资源约束不再做本地全量/release编译。真实CLI/共享实例验证及最终main/forced全量交远端发布门禁，尚不宣称通过。
- 下一独立补丁：父代理接手账号默认30s保护、目录发现/禁用及跨实例保护，不混入本次重试发布。

## forced-main 适配

硬排除集合从请求预算交给 provider，再进入 manager 的候选过滤与 sticky 检查，发生在 fast/priority 之前；使用现有 dispatch_model_filter，保持 resolved upstream model。forced-main 的 forced_model/summary/identity/interleaved过滤保持其原实现；合并不能用请求model替换最终上游model。thinking是否交付用计费补丁统一Delivery观测；合并最终计费main后再验证。


## 统一权威修订与当前验证边界（2026-12-02）

初版叠加覆盖会形成两套控制；已按最新评审改为一次性迁移，管理界面取消inherit与usage-only/idle/read独立开关，关闭主开关不再走旧恢复。完整显式默认和字段缺失迁移使用同一后端构造；保留旧非法工具、合法空对象工具、tool-only、stop_sequence和提交屏障判断。补齐非流式未完成非法工具与过滤后零输出场景，过滤后仍有有效正文或thinking不得转空。最后收敛变更只完成rustfmt/diff和UI TypeScript检查，尚待远端Rust CI，158项通过针对收敛前实现，不能当成最终SHA全量证明。

紧急计费与已完成协议按最终指令合批：main `v0.0.274`，release commit `ef936041`，镜像workflow `46690856463` 已成功（amd64/arm64/manifest）。本重试专项继续独立后批，不重写该发布head。

## 上游重试成本口径

最终 `UsageRecord.raw_usage` / 原始费用字段仍代表末次响应，不把各次上游成本相加冒充一次成功输出。换号前的失败attempt分别在 `error_metadata.upstreamRetryAttempts` 保存credential ID、attempt、reason、metadata tokenUsage、metering和基于该次原始token的originalCostUsd/pricingAvailable；最多100项，受共享推理发送硬上限进一步限制，不保存请求正文。该数组用于对账失败attempt已耗积分，客户计费仍只由实际交付和最终计费模块决定，诊断不叠加客户账单。

默认契约修正：旧总开关关闭迁移后新主开关也关闭；旧总开关或状态恢复关闭时不额外启用模型资格换号。新安装默认开启资格恢复、最多额外1次，这是新增场景默认；`filtered_output` 无论旧普通错误次数如何，默认error/0次额外重试，需明确配置才能重试。管理UI的默认与该后端契约一致。

## 既有配置库存与权威映射

本专项只统一本地 Kiro 空回恢复。外部池的计费已由紧急补丁覆盖，但其恢复和early_commit策略保留独立权威。

| 既有配置 | 原决策用途 / 源码依据 | 本次归宿 | 新主开关关闭时 |
| --- | --- | --- | --- |
| `kiroUpstreamStreamRetryEnabled` | 首输出前普通恢复，`handlers.rs LocalStreamRetryConfig::legacy_rule` | 缺新字段时一次迁移为新主开关与场景动作；之后仅控制未归类为空回的通用故障 | 空回不读该旧开关 |
| `kiroUpstreamStreamRetryMaxAttempts` | 普通总尝试（含首发），同上 | 迁移为对应场景maxRetries = attempts−1；旧控件仅非空通用错误 | 空回不回退旧次数 |
| `kiroUpstreamUsageOnlyRetryMaxAttempts` | usage-only专用总次数，`retry_non_stream_empty_turn` / EOF专用分支 | 一次性迁移到usage_only.maxRetries；移除旧UI控制 | 不重试 |
| `kiroUpstreamStreamRetryOnIdleTimeout` / `OnReadError` / `OnStatusError` | 超时/读取/状态错误可重试，`legacy_rule` | 一次性转逐场景action；状态开关继续控制未归类的通用状态错误 | 空回不读旧分支 |
| `emptyTurnErrorStatusCode` | 失败HTTP 502/503/529，`empty_turn_policy::empty_turn_status` | 保留；只决定错误表示，不决定是否重试/计费 | 继续决定零输出错误状态 |
| `emptyTurnRetryBackoffMode` / `BaseDelayMs` / `MaxDelayMs` / `JitterPercent` | 空回重试间隔，`empty_turn_policy::empty_turn_retry_delay` | 保留节奏，受共享deadline/hold约束 | 无重试，不等待 |
| `credentialEmptyTurnCooldownEnabled` | 空回是否全局账号冷却，`KiroApiCompletion::report_empty_turn` / `KiroStreamCompletion::report_empty_turn` | 保留；独立账号健康反馈，不能被恢复开关抹去 | 仍按失败事实反馈/冷却 |
| `credentialDegradeEnabled`、score、halfLife、successDecay、probe、weights | 模型级有限衰减降权，`token_manager/degrade.rs` / `selection.rs` | 保留；软降权不能覆盖请求硬排除 | 仍记录失败与恢复 |
| `emptyTurnNudge` 注入 | usage-only重试派生续写，`usage_only_retry_request` / `prepare_usage_only_stream_retry_plan` | 保留路由注入开关，只用于usage-only | 没有重试不注入 |
| `streamPreOutputHoldSecs` | 静默hold到期提交协议，`SseStreamState` / keepalive分支 | 保留；提交后禁止重放 | 仍生效，不能绕过提交屏障 |
| `streamFirstOutputTimeoutSecs` / `kiroUpstreamStreamIdleTimeoutSecs` / 总时长 | 首输出/静默/总时长终止，`read_non_stream_body_with_first_output_deadline` / SSE select | 保留期限；场景规则仅决定首输出前恢复 | 仍按deadline终止，不自动重放 |
| `inferenceUpstreamMaxAttempts` / dispatch deadline | 本地、外部、MCP共享发送budget，`InferenceAttemptBudget` | 保留硬上限；所有额外次数受它限制 | 仍限制其它发送，空回恢复0次 |
| pool `preOutputStreamRetryMode` (`inherit/enabled/disabled/early_commit`) | 外部池首输出提交，`external_pool`流式入口 | 保留外部独立策略；本地新表不覆盖它 | 外部行为不变 |
| `externalPoolStreamFirstOutputTimeoutSecs` / 外部全局retry | 外部首输出超时及跨池有界恢复，`external_pool` | 保留，后续如要统一需独立设计 | 外部行为不变 |

三个配置入口均处理缺字段迁移：`Config::default` 直接生成全场景；文件 `Config::load` 在返回前取effective policy；PgSQL `load_runtime_config` 只在缺字段时用短事务SELECT FOR UPDATE重新读取同版配置、定向jsonb_set并推进版本，避免覆盖其它配置和并发重复迁移；`save_runtime_config_returning_version` 与Admin更新归一化并校验后持久化。`Config::apply_runtime_config_migrations` 也支持文件bootstrap；请求快照再取effective policy防旧配置工厂遗漏。UI不负责迁移权威。

远端旧预验发现并修正：非流式unknown completion不能沿用流式missing_completion默认恢复，现以可见独立场景non_stream_missing_completion（默认error）保留差异；EOF可合法冲洗的完整工具JSON视为有效输出，不进入空回恢复。ResponseBodyTooLarge继续固定限额错误，不套read_error换号。过滤场景先累计sanitizer.push/finish保留内容、reasoning/redacted与合法工具，只在最终零输出时应用新空回动作；原混合泄漏硬错误保留。对应HTTP反例、合法工具与PG并发单次迁移测试已增加，等待下一轮远端CI。
