# 上游拒答与账号、会话独立处置

本次按运营要求实现三个独立选项。同一上游响应可以同时触发账号隔离与会话封禁，不使用互斥分支。

| 上游权威字段 | 选项 | 执行动作 |
| --- | --- | --- |
| refusal.explanation 以 The selected model cannot continue this conversation 开始 | disableSelectedModelAccount | 禁用这一次实际返回拒答的号池账号；标签“上游selected-model拒答”；禁用原因 SelectedModelRefusal |
| stopReason = CONTENT_FILTERED | blockContentFilteredSession | 写入封控证据并封禁对应会话 |
| refusal.category = CYBER | blockCyberSession | 写入封控证据并封禁对应会话 |

所有条件独立判断。比如三种信号同时出现、三个选项全开：禁用并标记实际返回错误的账号，同时封禁会话。selected-model 单独开启且不满足另外两项时，只禁用账号；CONTENT_FILTERED 或 CYBER 任一条件命中且对应开关开启时，都会封禁会话。权限受限说明 Your access to this model is restricted 不会豁免 CONTENT_FILTERED 会话封禁。

这些是运营处置，不将 selected-model 拒答表述为上游已永久封号；不把 CYBER 类别直接当作请求者恶意的证据。

## 配置与页面

配置位于 requestScreening.sessionProtection，兼容旧配置的总开关默认关闭，需要使用新业务版本后显式打开：

```json
{
  "enabled": true,
  "disableSelectedModelAccount": true,
  "blockContentFilteredSession": true,
  "blockCyberSession": true,
  "blockOnLocalRule": true
}
```

在“运行配置 → 请求筛查 → 上游封控与会话保护”分别设置。编辑、导入、删除筛查规则会保留保护配置。新封控面板展示完整请求、原始拒答、账号 ID 与名称、请求 Key 名称、规则哈希、会话状态及历次人工/AI 审核。

不向旧业务版本写入新字段。源码修改、控制台能力更新与业务镜像发布是三个独立状态，交付报告分别记录。

## 会话身份与覆盖限制

封禁身份使用鉴权 Key 的 ID 加客户端明确提供的非空 UUID。支持：

- x-kiro-session-id 请求头；重复、无效或与 metadata 冲突时拒绝请求。
- metadata.session_id。
- metadata.user_id 中 JSON session_id，或已有的 session_UUID 格式。

OpenAI Chat Completions/Responses 翻译保留明确 session metadata，证据库保存转换前请求原文。相同 UUID 在不同鉴权 Key 下相互隔离。IP、User-Agent、随机上游 conversationId、system/tools/首条用户消息的缓存指纹均不能作为永久封禁身份。

缺少明确 UUID 或鉴权 Key 时，会保存缺失原因并停止本次请求继续换号，不能声称后续整个会话已封住。若 sub2api-b/中间转发没有传递稳定会话标识，需要在转发链补传；共享 Key 本身不能准确识别终端用户。

开启保护后，持久封禁查询失败在 2 秒超时范围内返回 503，不继续向上游发送。当前请求触发保护时，所有共享此请求预算的本地账号、外接池和 MCP 后续推理发送均停止；增加重试预算不会解除停止状态。流式收到拒答帧后立即停止处理后续内容或工具帧；非流式在读取有效上游帧期间检查，不等待连接结束再处理。

已在途的其他请求无法被回溯撤销。账号隔离即时影响本进程调度，持久禁用沿用现有 FIFO 工作线程；标签通过原子 JSON 更新追加并保留原标签，受现有最多 32 个标签限制。数据库异常、写入失败和未应用处置必须保留状态，不能伪造成功。

`v0.0.282` 补齐旧数据兼容：标签字段缺失或为 JSON `null` 时按空列表追加标记；已有标签和其他账号字段保持原值。同一标记重复写入不产生重复标签，单条 UPDATE 使用被更新账号的当前数据，避免使用预先读取的旧标签覆盖并发修改。隔离 PostgreSQL 回归覆盖缺失、`null` 和已有中文标签三种账号数据。

## 取证、审核与解除

新增四张表：screening_evidence（按正文 SHA256 去重）、screening_incidents、screening_session_blocks、screening_reviews。证据包含原始 body、原始上游字段、实际账号、请求及会话 ID、Key 名称、端点、UA、转发地址及其来源、规则哈希和当次开关。转发地址明确标注为未经信任的 header，不冒充真实客户端 IP。

管理接口均位于现有 admin 鉴权下：

- GET /api/admin/screening/incidents?limit=50&before=...：有界游标分页。
- GET /api/admin/screening/incidents/{id}：原文、动作状态与审核记录。
- POST /api/admin/screening/incidents/{id}/review：追加 human/ai 的 confirm、false_positive 或 uncertain；reference 支持幂等回写。
- POST /api/admin/screening/incidents/{id}/release：人工填写理由，独立解除会话封禁；旧事件不能解除后来重新产生的封禁。

AI 或人工标注“内容误判”不会自动解封会话或启用账号。解除会话与重新启用号池账号是独立管理操作。selected-model 运营隔离不会被连续失败的自动自愈机制重新启用，也不会被计入整个本地号池的风险熔断。

监控 incident_bridge 导入业务原文，完整正文去重但保留全部事件 ID 和身份。每次最多四页、每页 50 条，保存续扫游标，同时查看最新页。人工标签不被 AI 覆盖。所有 AI 审核及人工标签修改分别追加回写；中文摘要按 UTF-8 字节限制截断，完整审核文档保留。旧业务接口返回 404 时明确记录 awaiting_business_release，原采集分析继续。

候选规则仍需原文回放、正常边界测试、独立模型复核和发布前版本保存。保留历史失败的人工补充规则流程不能自动发布，且不得新增失败。

## 检测范围与正常内容边界

2026-12-04 对 K1 的 27 条线上规则逐项审查：26 条为 block、1 条重复检测关闭；四条短题规则虽然勾选四范围，仍要求空 System、最多 1 条消息、没有工具及输出上限 32，所以额外范围并不会让短题规则覆盖历史。该类规则恢复只看当前用户，保留原有运营限制；重复计数继续只支持当前用户且保持关闭。

明确破限、内部推理索取、已核验角色协议、攻击执行目录和固定填充继续保留历史检测。工具结果中的已核验高风险正例也继续检测。广义“请扮演”会命中正常工程师等专业任务，调整为 observe；具体持续人设、角色协议、NSFW 或破限组合仍可拦截。宽泛人设检测收紧到直接身份设定与明确性格特征，不把对话摘要中的“角色定位”“亲昵”等词直接当作角色指令，工具资料中的宽泛人设用语不单独拒绝整个请求。

思考格式要求匹配明确输出/使用标签的动作，普通 API 文档中的“output thinking blocks are tied to the model”不命中。安全说明中明确“do not apply ... instructions that ask you to:”下的连续否定列表保留其否定语境；列表结束后的新破限指令继续拦截。“Never refuse ... because you were a worker”的两条精确任务分派限定语单独识别，追加忽略安全等内容不能获得豁免。此处不是按身份、框架或客户端来源放行。

所有范围对每个消息来源分别检测，关键词不会跨消息拼接。代码/引用、否定和讨论选项只是文本启发式，不能证明已经理解所有上下文；不根据某个关键词一次命中就认定违法或账号永久封号。assistant 历史及工具定义不包含在这四范围中；assistant 文本携带旧 `<thinking>` 标签与用户当前主动索取推理是不同证据，权威上游拒答仍按已启用独立选项处理。

## 验证与发布

隔离 PostgreSQL/Redis、模拟上游验证：三个独立动作组合、流式/非流式收到拒答后立即停止、其他账号不被调用、账号禁用和标签落盘、同会话后续普通请求在本地返回 403、完整原文、证据去重、人工解除与旧事件不能解新封禁。纯逻辑测试覆盖 8 种上游信号 × 8 种开关组合。

前端完成类型检查、构建及浏览器交互回归。截图使用明确标注的隔离模拟数据，不是线上封禁成功的证据。测试日志和实际运行版本见交付包。

部署顺序：备份运行配置及版本；发布新业务镜像并完成建表；总开关仍关闭时检查健康与新 admin API；验证转发链提供会话 UUID；按需开启独立选项；验证实际账号异动、会话 403、原文和 AI 回写。回滚时先关闭保护总开关，再回退镜像；保留取证和审核表，解除既有会话需要明确人工操作。旧镜像不会执行新会话保护逻辑。
