# 上游拒答、错误标签与独立费用收据

## 账号与会话是两种处置

`requestScreening.sessionProtection.enabled` 控制会话保护和配置的账号处置。它不关闭入站本地筛查规则。本地规则通过自己的 `action` 启停。

`The selected model cannot continue this conversation` 表示该次会话收到上游拒答，正常账号也可能收到。`disableSelectedModelAccount` 默认 **false**。运营明确开启它时，服务会禁用发生拒答的账号并保留 `SelectedModelRefusal` 和 `上游selected-model拒答` 标签。这是运营隔离，不是上游永久封禁结论。

完整 `Your access to this model is restricted.` 提示和独立错误码 `model_access_restricted` 支持 metadataEvent、EventStream error/exception、HTTP 2xx JSON 错误体。`blockModelAccessRestrictedSession`、`disableModelAccessRestrictedAccount` 是两个独立选项，默认均关闭；后者使用 `ModelAccessRestricted` 和 `上游模型访问受限` 标签。策略禁用不触发全池风控熔断，也不会自动恢复账号。

`blockContentFilteredSession`、`blockCyberSession`、`blockOnLocalRule` 分别控制会话封禁。没有鉴权 Key 和客户端明确提供的会话 UUID 时，只能停止本次请求继续换号，不能把它描述成后续整个会话已封禁。账号状态、内容审核和会话状态分别保留。

forced 版本的内部摘要调用继承主请求的保护配置和会话身份。摘要收到受控的 metadata、EventStream error/exception 或 HTTP 200 JSON 错误时，原始请求和上游原因照常入库；停止结果传回主请求，不会因摘要失败回退到硬裁剪而继续发送同一请求。是否禁用账号仍由独立选项决定。

## 可扩展上游标识

`upstreamErrorMarkers` 在管理页中一行一个，最多 64 行，每行 1–256 字符。匹配不区分大小写，任一包含即命中，只查看可信上游事件中的 stopReason、refusal category/explanation、error code/message。用户请求、助手生成正文、工具结果和错误 JSON 的其他任意字段不参与匹配。

`blockMatchedErrorSession` 独立控制自定义标识是否封禁会话。会话保护总开关仍须开启。单纯添加标识不会启用账号禁用。

## 返回给调用方的原因

策略停止在响应提交前返回 HTTP 403；提交后返回 SSE error。正文包含明确原因和稳定字段：

```json
{
  "type": "error",
  "error": {
    "type": "permission_error",
    "code": "model_access_restricted",
    "source": "upstream",
    "tags": ["upstream_error", "upstream:model_access_restricted", "policy:request_stopped"],
    "message": "Your access to this model is restricted. You can continue using other available models. This request was stopped by the refusal protection policy."
  },
  "request_id": "req_example"
}
```

本地规则使用 `local_screening_rule_blocked`、`local_reasoning_extraction_blocked`、`local_session_blocked`；标签包含 `local_interception` 和具体规则 ID。上游类别使用 `upstream_cyber`、`upstream_bio`、`upstream_reasoning_extraction` 等代码，保留 `source=upstream`。OpenAI JSON、Chat Completions SSE、Responses SSE 转换保留 code/source/tags。

上游原始错误、内部账号和敏感细节继续保留在管理端；调用方的错误正文不包含号池账号标识或原始凭据。`upstream_refusal_policy_blocked` 是本地保护执行结果，原始上游原因由 `upstreamRefusal` 和 `riskError` 共同保留。

`deliveryBilling` 是计量诊断。成功记录携带它时，管理页显示“计量与计费详情”，不会仅据此显示“错误元数据”。

## 风险拒绝附加用量

`requestScreening.sessionProtection.handlingFee.enabled` 与会话保护总开关分离，默认关闭。命中收费范围的最终拒绝，按既有 usage 计费路径结算**附加输出 token**，真实上游用量另存。成功结算的预检拒绝返回 HTTP 200 普通拒答消息及标准用量，未收费时沿用 400 或 403 错误响应。

`handlingFee.chargeableReasons` 缺省只包含前两项。单独选中后续会话时，首次拦截不收费，之后同一会话每次被直接拒绝才收费。全选表示涵盖全部五类拒绝，空列表关闭所有原因。

| 配置值 | 收费条件 |
| --- | --- |
| `content_filtered` | 上游明确内容过滤且完整终止 |
| `cyber` | 上游明确 CYBER 拒绝且完整终止 |
| `local_rule` | 本地规则或推理提取检查导致最终拒绝 |
| `third_party_moderation` | 模型审核导致最终拒绝 |
| `existing_session_hold` | 已封控会话再次请求，按当前策略直接拒绝 |

仅记录、转池成功、普通空回、模型权限不足（包括 `model_access_restricted`）、selected-model 会话无法继续、认证失败、限流、审核异常、网络故障、5xx、未知原因及可信内部探针均不因这些事件收费。内部探针 Key 必须显式标记，默认关闭。`upstreamErrorMarkers` 只用于风控和会话保护。

USD 折算模式和直接 token 模式都会先得到目标附加量，再按 `maxAddedOutputTokens` 封顶。缺省上限为 100,000，服务硬上限也为 100,000；旧配置缺字段时保留原 enabled 状态并使用有限默认值。这里限制的是**附加量**，真实上游输出不会被裁短；总 billable output 可以是原始输出加上封顶后的附加量。超大的美元配置或直接 token 配置不能绕过 cap。附加用量为零时不增加输出 token。

每次上游尝试独立判定资格。拒绝后切换账号、fallback、重试或救援会清除当前收费候选；历史 marker 只留在审计信息中，不能使后续成功结果追收费用。只有最终对外结果仍是允许收费的可信内容拒绝，才会产生一次收费决定。账号模型权限错误和技术错误即使碰巧匹配风控 marker，也不会进入收费白名单。

最终附加量在终态响应处理时选定并固化为同一份不可变决定。Messages JSON、Messages SSE、Chat Completions、Responses、本地账号、外部池、重试/救援后的 usage recorder 都读取这份决定；不会由各协议再次按配置各算一次。SSE 在 `message_stop` 或协议对应的干净终态确认前暂存终态 usage，不把附加量提前写入流式 usage 预览；传输中断或本地处理失败会丢弃尚未确认的收费候选。最终响应 usage、内部 usage 记录和费用审计应对应相同的 billable output token 数。

每次尝试的费用决定包含待定、最终不收费和收费三种状态。记录器确认最终不收费后，后续响应投影不能再次依据历史风险证据计算费用；只有新尝试或跨池转移可以重新开始判定。会话保护在收到拒答 metadata 后立即停止读取、尚未确认上游干净终态时，按 `policy_abort_unconfirmed_terminal` 封存不收费决定。真实上游 input、output、cache 和 TTL 用量仍保留为原始证据。`errorStatusCode` 记录实际上游状态，`publicErrorStatusCode` 记录对外状态；例如上游 HTTP 200 内的拒答可对外显示 403 或配置的 400，两个字段应分别反映实际来源。

结构化技术错误的 `type` 和 `code` 分别检查，任一字段表明认证、限流、超时或服务故障时，都不能被另一字段里的内容风险标记覆盖。后续可信权限或技术故障即使不匹配自定义风控关键词，也会清除之前的收费候选；普通 usage 更新不会被误当作新故障。

附加费配置为有效正值时，公共响应处理链会将本地和外池工具调用及后续事件按原顺序暂存，干净终态确认后再释放；最终拒答、技术错误或传输中断会移除未提交的工具调用。该链中的 JSON 最终可信拒答同样移除工具块，保留真实文本和 usage 基数。正常工具完成保留原有顺序与内容。费用关闭时不启用这层外部响应处理；本地仍使用既有工具暂存与超时/大小兼容逻辑，不能据此承诺所有工具必等终态。

接入网关应按既有 usage 计费语义处理附加 output token；需要核对某次判断时，以 usage 记录的 `handlingFeeAssessment` / `upstreamTokenSurcharge` 为内部审计数据，不要把风控 marker 或中间尝试记录直接当作最终扣费依据。
