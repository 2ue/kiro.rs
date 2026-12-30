# 拒答账号保护与模型目录复核

Role: 后续独立账号健康改造，接续 safeguards/空回分析。
Status: 本地实现完成，静态检查通过；Rust编译与测试尚未运行，等待独立远端CI。当前紧急计费/协议发布不等待本项。
Baseline: `origin/main ef936041`，2026-12-02。

## 明确行为

1. 使用真实 refusal outcome 上报，流/非流只上报一次，释放容量，不清失败、不增加成功。计费仍独立按实际交付结算。
2. `refusalProtection` 为可见配置对象：默认开启、账号级30秒保护；相同逻辑请求/原因在有界窗口去重，raw总量与deduplicated count区分。内容拒答只作为保护/诊断，不按累计次数永久禁用。
3. 模型访问受限使用已有 MetadataEvent 的精确指纹，不由任意 `restricted` 词或HTTP200推断。立即触发短保护和后台完整目录复核；不在请求里同步拉模型。
4. 本进程singleflight和最小间隔、跨实例Redis TTL claim、固定有界任务槽、已有ModelDiscovery辅助并发与发送预算共同限制发现。Redis失效时停止跨实例发现，不让每实例放大请求；本地短保护仍成立。
5. 上游 `models` 必须显式非null数组，每条modelId非空，所有分页成功且无循环才是完整目录。缺失/null/错误/429/超时/坏条目不等于空列表。明确空数组仅在该完整合同成立时可用于无Claude判断。
6. 后台结果应用受凭据storage revision和runtime generation双CAS约束；旧任务不能覆盖手动启用、删除重导、模型过滤器编辑或凭据更新。成功完整目录无任何Claude，自动禁用原因单列 `NoClaudeModels`，不混Manual/Quota；成功仍有Claude则只记录目录，不将空名单解释为“不限制”。
7. raw category/explanation/stopDetails保留usage现有有界对象；新增有界账号事件只保存拒答原文和计数，不保存业务请求正文。原始成本/积分不归零。

## 实施边界

- 新增配置、Admin DTO/UI配置入口、manager保护/计数和provider后台复核；不改变本轮计费结算。
- 复用重试分支的权限分类接口，后续合并时不得用字符串搜索替代结构字段。
- 冷却是硬资格约束，fast/priority/sticky和软降级不能跳过；无候选有界失败。
- `NoClaudeModels` 不进入通用自动自愈；需要手动或单独受控目录复核恢复。
- 本地仅静态/低资源检查，不运行Cargo测试/全量/release/CLI，完整编译和并发fixture交远端CI。尚未运行的测试不写通过。

## 验收

- 100并发同一拒答按逻辑请求去重，单账号目录任务最多1个；跨实例同一账号claim只有1个，容量饱和无无界排队。
- models缺失/null/坏项/分页失败/循环/超时不会禁用；合法空完整目录触发NoClaudeModels。
- 手动恢复/删除重导/revision或generation变化时后台旧结果无效。
- 保护默认30s且账号级；配置禁用时仍保留原文和统计，不影响空回零费与partial计费。
- 普通内容拒答不触发目录发现，不把拒答次数累计成永久降权。


## 既有开关与新保护的优先级

| 既有配置/入口 | 旧语义和源码 | 与本项的关系 |
| --- | --- | --- |
| `credentialEmptyTurnCooldownEnabled=false` | `KiroApiCompletion::report_empty_turn` / `KiroStreamCompletion::report_empty_turn` 仅释放和记录旧degrade信号；打开后按流错误配置冷却 | 本次保留。refusal由独立`report_refusal`进入健康保护，不把空回总开关改成拒答开关 |
| `credentialUpstreamFailureCooldownEnabled=false` | completion的upstream body/stream failure默认不冷却；连续故障集中或显式开启时走瞬态策略 | 本次保留。明确refusal不是5xx/传输故障，不受该开关抑制 |
| `credentialStreamErrorCooldownSecs` | `report_transient_failure_kind` 的流错误基础秒数，含退避、抖动及pool-wide cap | 本次保留。拒答固定保护独立使用`refusalProtection.cooldownSeconds`，不复用该退避倍率或pool-wide cap |
| `credentialDegradeEnabled` | `record_degrade_failure` 按模型衰减；全池劣化时存在软恢复，允许探测 | 本次不将拒答计数放进永久/无限degrade。拒答用全局cooldown硬排除，fast/priority/sticky仍经`entry_cooldown_remaining` |
| `refusalProtection.enabled` | 默认true，账号级30s；metadata一到就上报，partial也不计成功 | 仅控制拒答保护，关闭不改旧空回、异常、计费规则；目录复核另有可见开关 |

本地更新只延长已有`cooldown_until`；Redis原有`set_scheduler_cooldown` Lua比较existing.until_ms并保留较晚值，因此不会把quota/429的更长冷却缩短为30s。Redis旧空快照尚未见到异步保护写入时，`redis_runtime::apply_scheduler_state_to_entry`保留尚未到期的本地refusal保护。既有冷却无需新增软例外，降权的全池软恢复不能绕过冷却资格条件。

## 最终实现与约束

- 流式在解析Metadata后、process/retry前上报；非流在每attempt完整decode后、pre_output_failure/retry前上报，最终收集处的重复hook由completion原子幂等消除。合并重试分支时保留早期hook，不只放最终report_success位置。
- 原始错误仍由usage重试分支保存结构化stopReason/stopDetails。账号事件另存默认4KiB的`rawDetail` JSON；超限保留UTF-8边界的truncatedJson和标志，不替换usage原始成本/积分。
- 计数采用固定窗口和每账号128去重摘要，最多4096账号；观测容量满仍执行保护和发现。计数不直接改变永久资格或累加扣分。
- 发现由同账号Redis TTL claim、进程2槽、跨实例2槽、2秒入场间隔（最多30次/分钟）共同限制；已有ModelDiscovery辅助许可、最多20次HTTP发送及分页循环检测继续生效。任务不无界排队，Redis故障不放大成每实例发现。
- 成功目录保存在独立`verifiedModelCatalog`及5分钟有效期，与手动白/黑名单取交集；缺失型号在有效期内撤下，过期恢复受控探测。手动enable或模型列表/过滤器刷新清该快照。没有Claude时`NoClaudeModels`持久禁用，旧TooManyFailures自动自愈不会恢复它。
- Claude识别复用现有Claude版本解析器。模型ID缺失/null/空白、分页错误/循环/预算耗尽，以及未识别的提供方命名均不作为无Claude证据。新提供方命名需扩充识别后才能用于权限收回判定。
- 目录写回使用原凭据storage revision和runtime generation双CAS；同账号Admin恢复/删除重导/字段更新造成冲突时不覆盖。旧目录任务不更新手动白/黑名单。

## 本地验证与待验收

已完成：`rustfmt --edition 2024 --config skip_children=true`静态解析、`git diff --check`、已有TypeScript依赖的`tsc --project ui/tsconfig.json --noEmit --pretty false`（exit0）；临时node_modules链接已删除。没有运行Cargo命令、Rust编译、Rust测试、release构建、CLI或负载测试；没有启动新服务、变更测试实例/生产或推送/tag。

新增但**未运行**的Rust测试覆盖：计数固定窗口/去重/观测满保护、长冷却不缩短、配置边界与UTF-8截断；目录显式空与null/缺字段/坏项区别；目录TTL、手动过滤器交集；PgSQL review CAS、手动恢复fence、未知命名不禁用、NoClaudeModels不自动自愈及人工恢复清目录。既有provider分页成功/循环/全局20次预算回归继续适用。

远端独立分支CI仍需证明全部测试、Clippy和构建。跨实例同时拒答/Redis故障/进程取消期间slot回收属于尚未实测的验证缺口；当前提交不能称为已完成发布验收。合入main后需再比较forced-main的账号字段/调度分支，不覆盖forced特有代码。


补充入场边界：本地singleflight占位和账号Redis claim先阻止同账号并发；全局rate/slot拒绝且没有发送模型请求时，使用本attempt token比较删除账号claim和自有rate claim，再按started时间匹配移除本地占位，允许后续请求复核。Redis错误导致释放结果不明确时保留有界TTL。任务取消/进程退出遗留的全局槽由timeout+3秒TTL释放；不会排无界队列。此边界随静态修订提交，仍等待远端验证。


远端CI首轮发现并定位了一个真实CAS缺陷：手动enable清目录后再单独写runtime patch，底层disabled标志写入会推进凭据revision，内存仅同步runtime而留下旧storage revision，导致下一次目录review拒绝应用。修订将enable、清verified目录和runtime generation推进统一使用现有原子credential/runtime CAS，保留revision/generation双fence；集成回归增加enable后DB与内存revision一致性断言。原失败为3235 passed/1 failed，不将其记录为通过；修订仍待远端CI。


管理语义接线：`NoClaudeModels`纳入账号异常结构化原因，优先于残留额度耗尽快照；路由场景复用同一不可用原因集合排除该账号（手动禁用与连续失败仍保留）。UI显示“无可用 Claude 模型”，库存来源筛选支持该移入原因。既有health分类回归扩充该原因并断言路由不可用；仍不本地运行Cargo。目录`models`缺失/null现在全局显式解析失败，合法显式空数组才为空目录；defaultModel/supportedInputTypes等原nullable兼容保留，未知模型namespace仅放弃自动健康写回/NoClaude禁用，不阻断普通目录读取或推理。

## 2026-12-02 k1 再次生产只读复核

k1仍运行0.0.274，尚无本主题已合入0.0.275/276的拒答保护与目录复核。固定5分钟1183请求中342个empty/refusal，全部零费；少数账号集中重复。已核对发布CI，目标普通主线0.0.276可用；完整Rust/PG/Redis门禁在其发布任务成功，不再将该已发布实现描述为未验证候选。生产部署另计，当前仅准备固定digest应用级升级/回滚，尚未修改生产。[本轮证据](../../../../../feature/evidence/k1-empty-response-followup-20261202/README.md)。
