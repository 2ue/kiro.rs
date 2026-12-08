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

## 独立处理费

`handlingFee.enabled` 和 `handlingFee.amountUsd` 独立于会话保护总开关，默认关闭、金额 `0`。金额是最终固定美元费用，最多 8 位小数，上限 1000 美元；不是模型生成 token 的计数。金额不叠加用户或分组的 token 售价倍率。

同一份 `upstreamErrorMarkers` 同时供会话保护和费用收据使用。只有上游错误命中且金额为正时生成收据。本地规则拦截、会话已封禁、普通成功响应不生成上游处理费。真实 usage、错误响应、账号选择和重试策略不因计费开关改变。

收据保存在已有风控事件中，包含原始请求证据、上游错误、规则版本、命中标识、金额和 `settlement=receiving_gateway_required`。`handlingFeeAssessment` 是收据试算记录，不能当作已经扣款。

启用且金额为正时，推理响应头附带 `x-policy-fee-lookup: v1`。接入网关在该次响应完成后，用同一个上游鉴权 Key 查询：

```text
GET /v1/request-billing/{request_id}
GET /cc/v1/request-billing/{request_id}
```

`/na`、`/ha` 同样支持。查询是只读操作，按鉴权 Key 隔离；找不到对应收据时返回 404。返回版本 1、USD、scale 8、整数 `amountUnits`，避免浮点精度变化。推理错误正文不附加金额。

接入网关必须明确启用收据结算并设置单次金额上限，按自己的原始业务请求合并内部重试和多个账号产生的收据，利用独立的固定幂等键入账一次。账单应把费用标为 `policy_fee` / `upstream_handling_fee`，真实输出 token 为 0 时仍保留 0。该费用不得伪装成上游 token 成本，不应占用上游账号的 token 成本配额。

常规 sub2api 不会自动消费此收据协议，需要配套接入适配。多层中继每一层的结算边界必须明确，不能假设通过普通错误体就已向最终用户扣款。未提供结算金额、未开启接入方开关或未升级接入链路时，保留默认关闭状态。
