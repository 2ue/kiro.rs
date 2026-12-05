# 按账号支持模型选择 forced 兜底：调度实施契约

状态：已发布 `forced-v0.0.302`，正式提交 `8074c7dc`；完整 CI、运行验收与双架构镜像见[发布证据](../../feature/evidence/account-target-validation-20261205/README.md)。下文“最新已确认契约”为当前行为，后文保留早期调研。

## 2026-12-05 最新已确认契约（取代下文早期方案）

状态：实现、验证与发布完成。两功能只进 forced-main；思考策略独立双线已发布 main285/forced295。

- 核心是账号直接设置 `forcedTargetModel`，未设继承全局精确覆盖→族规则→defaultTarget。不是从账号支持列表自动猜目标，不增加账号/模型优先模式。
- 普通请求在真实账号目标组合上先检查权限/route/health/RPM/concurrency，再保持现有Fast/priority/负载；实际model贯穿转换、窗口、缓存和usage。
- 图片整轮切换。`imageRouting.candidates` 为人工有序列表，每项可配置 `requireExplicitSupport`，默认false；顺序不读取价格。候选内继续账号调度，前项没有当前可调度账号就看后项；所有暂忙时才走原有有界排队。
- `imageRouting.textOnlyModels` 明确列出只支持文本的模型，未设置能力限制视为支持全部输入。`onlyWhenUnsupported=true` 时只有账号实际目标被标成text-only才走视觉候选；false时含图始终按候选列表选择。
- 账号模型限制未设置时按原有不限制规则处理；只有明确支持模式才要求白名单/有效verified目录。已知缺失、黑名单、套餐及有效验证权限继续过滤。全局能力目录不能单独证明账号权限。
- 没有任何Claude但仍有Qcoder等模型的账号，在forced服务中保留；完整目录为空才可按既有策略禁用，不能把有效文本账号误禁。
- 跨模型失败重试复用原始语义请求，完整重新准备，保留共享发送/时间预算和单条最终usage；有备选时预留一次发送，防首模型耗光总预算。部分输出不重放，图片不删除。
- 当前/历史/tool_result图片都检测；检测发生在服务端上下文裁剪前，不能声称裁掉旧图的同一轮会自动回普通模型。
- 计费顺序：先按实际交付内容计算基础费用，普通完全空回对调用方零计费；已启用且由可信上游错误命中的拒答处理费优先，可独立产生费用。跨模型重建共享一次结算状态，保留原始上游成本，不能重复收取处理费。
- forced下非空无Claude目录保守保留账号，不声称其支持当前目标；真实发送仍由账号配置、有效验证目录和候选权限过滤决定。

示意：

```json
{
  "forcedTargetModel": "qwen3-coder-next",
  "forcedModelMapping": {
    "imageRouting": {
      "enabled": true,
      "onlyWhenUnsupported": false,
      "textOnlyModels": ["qwen3-coder-next", "deepseek-3.2", "glm-5"],
      "candidates": [
        { "model": "claude-haiku-5-5", "requireExplicitSupport": true },
        { "model": "claude-haiku-4-5", "requireExplicitSupport": false }
      ]
    }
  }
}
```

上例账号字段与全局字段分别归账号编辑和运行配置，不是一个API请求。型号只为例子，无型号特判、无价格排序。

真实Free参考证据见 [目录与真实CLI](../../feature/evidence/free-model-vision-20261205/README.md)：77个成功同步目录中65普通、11无Claude、1有5.5；旧候选真实Qwen文本/4.5图片及CLI Read通过，5.5两次429，不能记为5.5视觉已验收。最终新实现仍需定向矩阵、真实CLI和发布门禁。

## 以下为已被替代的早期调研与取舍记录

## 两种兜底如何共存

`defaultTarget` 继续处理外显模型没有命中精确覆盖或模型族规则的情况。新增 `accountFallback` 处理规则目标已确定之后，某个账号明确不允许该目标的情况。两种触发条件分别记录，不能共用一个含糊的 fallback 开关。

规则目标 P，备选依次为 F1、F2；对每个账号执行：

| 账号配置 | P | F1/F2 | 结果 |
| --- | --- | --- | --- |
| 空支持列表、无其它目录限制 | 未知 | 任意 | 保留 P，不因未知而用备选 |
| 非空白名单 | 允许 | 任意 | P |
| 非空白名单 | 不允许 | F1允许 | F1 |
| 非空白名单 | 不允许 | F1不允许、F2允许 | F2 |
| 非空白名单 | 不允许 | 均不允许 | 账号不进候选，不修改账号状态 |
| 黑名单 | 未排除 | 任意 | P |
| 黑名单 | 排除 | 备选未排除 | 按排除语义选择允许备选，不将黑名单解释为已验证目录 |
| 空支持列表，但套餐/新鲜验证目录限制拒绝 P | 拒绝 | 任意 | 不因“未设置列表”绕过限制；默认跳过账号，不把未知配置改写成账号白名单 |

P 被账号配置允许但处于并发满、RPM、冷却、代理不可用时，应执行原调度等待/溢出语义；不能把它改成 F1。模型级权限/限流也不直接等同于账号白名单缺失。模型目录的更新时间和验证有效期必须纳入候选重算。

## 优先级会改变价格和流量

例：账号 A Fast=2，只支持 Haiku；账号 B Fast=0，支持 DeepSeek；规则目标为 DeepSeek、备选为 Haiku。

- 账号优先：A+Haiku 优先；原 Fast 语义稳定，但价格可能上升。
- 模型优先：B+DeepSeek 优先；主目标成本优先，但 Fast 只在同一模型级别内竞争。

两种均可作为显式策略，旧配置默认关闭新能力。主目标与备选的支持判断必须按账号进行。不能先看全池是否存在一个支持 P 的账号，再向全池提交一个固定模型并声称实现了账号级兜底。

## 选择与发送必须一致

当前 `manager.rs` 的正常 acquire 已经统一处理：

1. 请求排除集、route policy、模型限制、健康、warmup、Fast、priority、sticky。
2. 并发本地预留及 Redis 确认。
3. RPM 预留、Token刷新、辅助请求预算。
4. 排队截止时间、风险保护、自愈与取消。

新增能力应把调度单元从一个 model 扩展为 `(credential, effectiveModel, selectionReason)`，而不是绕过 acquire 手工点账号。可复用同一个 acquire 主循环，现有单模型 API 通过单候选计划适配，关闭时保持原行为。

每个账号只生成一个有效目标，数量 O(账号数×备选数)；备选数量设上限并在配置保存时去重，不能在锁内复制凭据密文或大请求体。模型候选和大小写/Claude别名标准化在请求开始时完成，避免每个账号重复分配字符串。等待缓存必须包含候选计划的指纹，不能只按原模型缓存“无可用账号”。账号目录/配置更新后通过现有容量epoch失效。

## sticky、健康和重试

- sticky 绑定的是账号；每个新请求按账号的当前支持目录重新选择模型。图片约束发生变化不能继续使用不支持图片的绑定组合。
- `should_migrate_sticky_to_better_tier`、`get_bound_credential` 和 alternate/retry-target 检测都要消费同一模型计划；只改首次 select 会造成绑定或重试漏过限制。
- 模型级冷却、degrade score、success/failure 应使用实际模型；账号级保护仍使用账号ID。
- 失败后排除账号、跨Fast档溢出、共享发送预算、辅助预算、request identity更新继续沿用现有语义。
- 无实际出站的账号不消耗 inference send 次数。切模型不是额外的一次逻辑预算；实际新增HTTP发送才计数。
- 一旦已交付正文、思考或有效工具内容，不切模型重放。usage-only/零帧错误仍由既有空回分场景配置决定。
- 选择 F1 后继续遇错时，可换到只支持 P 的账号；不能把初次目标永久锁定成 F1，从而失去跨组重试。

## 为什么只改 modelId 不够

forced handler 在真正发送前已按目标决定：思考能力、context window、摘要/硬裁剪、缓存边界、请求转换、native reasoning附加字段、usage/pricing attribution。跨模型重试需要从同一份未注入原始语义请求重新准备这些派生物；不能反复在已注入/已裁剪的载荷上追加身份卡。

建议引入有界的本地请求准备器：请求原始快照只留一份，按被选中的实际模型按需生成转换后载荷；同目标可复用已准备结果。摘要调用按现有显式规则计内部成本，不为每个备选预生成摘要。取消时释放所有预留，不持有多个账号槽位。

出站模型、completion attribution、客户端流的模型上下文和 usage 最终模型要从同一选中结果产生。对外模型身份遵循现有 forced 行为，不能把它当实际上游计费模型。原始成本继续保留；完全空回不能新增对调用方计费。

## 与图片路由结合

图片约束先于账号候选。最终发送内容有图时，候选目标都必须有图片能力；无论是规则 P 还是 F1/F2，都不能通过账号兜底退回纯文本模型。图片整轮切换独立提交 `2f2148a9`，由发布子代理先验证和发独立版本；本项未混入该提交。

后续历史仍携图就仍需视觉模型。两阶段识图能让后续更多轮次回低价，但会增加调用、保存图摘要和有损语义，需单独配置及验证，不能隐式开启。

## 验证矩阵与重大风险

纯函数：空/非空白名单、黑名单、套餐、新鲜/过期目录、Claude别名、重复备选、图片能力、两个优先级模式。

调度：混合模型池 + Fast，sticky跨请求模型变化，目录热更新，RPM/并发/冷却与Redis释放，刷新失败换组，初次F1失败后P账号接管，强制换号排除高Fast原账号。

协议与计费：跨模型出站载荷重建、thinking field能力差异、context window收缩、相同display不同actual cache隔离、零输出及部分输出计费、SSE已提交不重放、取消租约清理。

资源：只用本地fake上游做并发和故障，记录slot/RPM/发送数守恒。真实CLI应包含普通文本、Read图片、含图后的文字下一轮。所有Rust构建串行并受6GiB构建预算与20GiB磁盘底线约束。

主要风险不是配置字段，而是跨模型重建与现有调度状态机一致性。实现前需要冻结上面的默认优先级；不能以一次成功请求替代重试、绑定与计费矩阵。未经验证的调度变更不随图片功能一起发布。

## 同类实现参考（本地冻结快照）

这次只对照已存在的参考仓库，不声称以下快照是其当前远端最新版本：

- [CLIProxyAPI ce07d18](https://github.com/router-for-me/CLIProxyAPI/tree/ce07d18)：`sdk/cliproxy/auth/conductor_selection.go` 的 `availableAuthsForSelector` 按账号解析真实模型后统一做可用性检查，selector 接收已预检候选；`selector.go` 的 `prevalidatedAuthCandidatesKey` 明确防止 selector 用外显别名或空模型重复应用无关模型冷却。这支持本项要求：真实模型的能力/冷却判断必须先完成，优先级消费相同的候选事实。
- 同快照 `conductor.go::Result` 分开 `Model`（实际上游）和 `RouteModel`（逻辑请求）；`conductor_home.go` 校验并发令牌的模型与实际 dispatch.Model 一致。可借鉴结果归属与模型租约一致性，不能复制其上下文字段而遗漏本项目的Redis lease和usage语义。
- 同快照 `internal/client/codex/models/models_test.go::disjoint-modalities-alias` 针对多个provider能力不一致，验证空能力交集不会错误恢复模板的 text+image。它证明“同一别名在某个provider支持图片”不能推出所有账号/路由都支持图片；它本身不是本需求的自动识图或图片切换实现。
- [jwadow/kiro-gateway a5292ca](https://github.com/jwadow/kiro-gateway/tree/a5292ca)：`kiro/model_resolver.py::to_runtime_model_id` 明确取消未知模型自动退到auto；`account_manager.py` 的单账号路径绕过模型目录预检，交由上游判断；`converters_core.py` 对未物化URL图存在跳过逻辑。本项目要求保留图片、明确账号支持限制及保持调度保护，不能照搬这些行为。

结论：这些参考能支持候选预检和实际上游归属设计，但本次搜索范围内未找到可直接移植的“低价文本模型 + 全历史图片约束 + forced账号兜底 + 部分输出计费”完整实现。不能据此声称社区已经修好了本项目的全部边界。

## 两阶段识图的成本与流融合后续

不能把“两次调用”直接等同于“总费用更高”。设 V 为视觉价格、L 为低价模型价格、I 为原始输入、O 为最终输出、P 为图片及识图任务提示、D 为图片说明输出，则：

- 整轮视觉：`costV(I, O)`；保留原始图片及完整任务语义，普通成功路径一次调用。
- 视觉预处理+低价执行：`costV(P, D) + costL(I替换为D, O)`；长文本输出和后续多轮时可能更省，增加一次延迟与识别摘要损失。

预处理的必要能力：

1. 识图输入必须包含这轮任务目的与图片编号对应，不能只做通用caption；代码截图、报错、UI布局、图表、OCR、相互比较需要不同细节。多图必须保留关联。
2. 按会话/调用权限边界缓存图片摘要，键至少包括图片内容摘要、识图提示词版本、任务需求、识图模型；不能仅凭图片hash跨任务复用简短caption。
3. 图片说明作为有来源标记的数据块插入，不能作为system指令。需要保留“来自视觉模型的说明，未直接读取原图”的事实，不能让低价模型声称自己看过图片。
4. 只能在明确开启的有损模式下将原图替换为编号占位符和说明；一份规范化历史贯穿后续请求。客户端重发相同历史图时不能重复识图并重复内部计费。
5. 预处理超时/失败不能把空说明当成功继续；明确选择失败、切整轮视觉或按规则重试。没有输出前才可重试，所有真实调用计共享预算。
6. 视觉说明阶段通常不作为客户端最终正文流输出；低价执行模型产生最终stream，保持一次message_start和终止事件。若需要展示预处理进度，应是协议允许的独立状态，不伪造assistant答案或thinking。
7. 每次视觉内部调用记录子调用成本和原始积分，最终调用记录实际模型成本；对外收费规则需明确是合计还是套餐包含。完全没有交付内容时不能因为内部识图成功而向调用方计输出费用；部分交付后按既有实际内容语义计费。

本轮整轮图片切换未引入上述两阶段机制，不声称已实现跨轮识图缓存或在历史图片仍存在时自动回到低价模型。

## 建议界面与配置结构

统一放在“收敛规则”内，保留原字段但把界面文案明确为“规则未命中目标（defaultTarget）”；另加“账号不支持时启用备选”开关、有序目标列表、调度优先方式。提示空列表账号继续使用规则目标。不是把原defaultTarget悄悄改成两个含义。

示意配置（待实施，不代表当前服务支持）：

```json
{
  "forcedModelMapping": {
    "enabled": true,
    "rules": [{ "families": ["opus", "sonnet", "haiku", "fable"], "target": "deepseek-3.2" }],
    "defaultTarget": "deepseek-3.2",
    "accountFallback": {
      "enabled": true,
      "targets": ["glm-5", "qwen3-coder-next", "claude-haiku-4-5"],
      "selectionOrder": "account_first"
    },
    "imageRouting": {
      "enabled": true,
      "target": "claude-haiku-4-5",
      "onlyWhenUnsupported": true
    }
  }
}
```

候选列表的顺序是人工配置偏好，不声称按实时价格自动排序。若选择 `model_first`，应在界面说明它会把Fast/priority作用范围收窄到同一模型级别。图片请求不应逐一尝试上述TEXT备选；先收窄为视觉候选，然后执行账号限制。
