# 空回恢复策略

Role: 空回恢复专项执行方案；计费口径由独立紧急补丁负责
Status: Implemented，聚焦验证完成；等待远端全量与发布，2026-12-02
Baseline: `e1a29f7f` / `v0.0.274`

## 目标与边界

先统计整条响应实际输出；已交付的非空正文、thinking、redacted thinking、有效工具和结果都不是完全空回。标识用于分类原因，不能代替输出判断。流式已提交任何协议字节（包括静默保留窗口到期的 message_start/ping）后禁止整轮重放。非流式尚未交付时可以有界重发，但本专项不改变计费结算。

本次把现有 usage-only、零帧、空/截断 JSON、缺少完成信号、工具参数不完整、读取失败、idle/首输出超时及模型资格故障收敛为 `emptyResponsePolicy`。一个主开关，逐场景选择 `retry` / `return_empty` / `error`，可配置额外重试次数、强制换号与次数耗尽动作。额外次数 0 表示仅首发，2 表示最多三次；仍受请求共享发送预算、截止时间、首输出静默保留窗口约束，不把多层次数相乘。

默认沿用旧首输出前重试次数与场景开关。新策略启用后场景覆盖优先；关闭表示取消新覆盖，回到现有行为。`return_empty` 仅接受整轮没有实际输出的响应；协议错误且已有输出保持原错误，不能丢弃输出伪装空回。下游空回零费、usage 原始用量/费用/积分保留，由计费专项保障。

## 分类与默认动作

| 场景 | 默认动作 | 默认换号 | 特殊约束 |
| --- | --- | --- | --- |
| usage_only | retry，旧专用次数 | 是 | 保留原续写 nudge/新会话标识派生，只用于此场景 |
| no_frames / empty_body / incomplete_body | retry，旧普通次数 | 是 | 不改变 JSON/解码诊断 |
| missing_completion / incomplete_tool | retry，旧普通次数 | 是 | 保留完整 `{}` 工具、tool-only、COMPLETED、stop_sequence 与可信侧信道判断 |
| read_error / idle_timeout / first_output_timeout | retry，继承对应旧开关 | 是 | 仅首输出前，已输出禁止重放 |
| model_access_restricted | retry，默认最多额外 1 次 | 是 | 必须精确匹配上游资格说明，不能靠任意 restricted 子串 |
| content_refusal | return_empty，保留 refusal | 否 | 内容分类终态禁止跨账号/模型反复尝试；仍保留原文供诊断 |
| filtered_output | error | 是 | 过滤后零输出才能判空；不能由拒答标识先判 |

## 调度硬约束

强制换号把失败账号写入请求共享预算的硬排除集合，provider 将其与路由排除集合合并；manager 在模型、健康、fast、priority、sticky 选择之前过滤。所有健康候选都劣化时的软降级回退也不能重新放行硬排除账号。低 fast/下一优先级可以接管，但仍须满足 resolved upstream model、route、RPM、额度与并发限制；无候选有界失败。forced-main 保留其强制模型/身份/summary/interleaved过滤，按最终 resolved upstream model 验证。

## 验证与发布

用单元测试验证 policy 校验/额外次数语义/主开关回退、资格精确指纹、内容拒答禁止 retry、强制排除高 fast/priority 和 sticky 账号、无候选终止；运行现有流式/非流式特殊场景回归和 UI 构建。所有 Cargo 经 scoped wrapper；运行时复用项目专属 19023，先等计费发布代理完成。发布前 rebase 最终 main，由发布代理独立合并/发版，再同步 forced-main。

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

