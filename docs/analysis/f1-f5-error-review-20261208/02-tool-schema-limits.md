# FERR-01：工具 Schema 超出后端上限

返回[总报告](../f1-f5-error-review-20261208.md)。本问题的确认依据是明确上游原因与出站 Schema，不是对工具名称或请求内容的猜测。

## 问题与现场

34 条请求均收到上游 HTTP 400。系统错误摘要是 `invalid tool use format`，但 `credentialAttempts.rawUpstreamError` 给出更具体的原因：

```text
$.message: tool 'sessions_spawn' parameters: 'maxLength' must not exceed 1000000.
$.reason: TOOL_SCHEMA_INVALID
```

另一些通过后端模型错误透传：

```text
tools[26].function.parameters: 'maxLength' must not exceed 1000000.
$.reason: TOOL_SCHEMA_INVALID
```

这两个片段是只包含诊断字段的实际错误摘录。它们不意味着实际工具内容长度已超过一百万；被拒绝的是**工具定义声明的最大长度**。

## 出站证据

| 工具 / Schema 路径 | 完整出站约束值 | 上游允许最大值 | 完整证据条数 |
|---|---:|---:|---:|
| `sandbox.properties.files.items.properties.content.maxLength` | 1,048,576 | 1,000,000 | 25 |
| `drama_project_create.properties.sourceText.maxLength` | 6,000,000 | 1,000,000 | 3 |
| `sessions_spawn.properties.attachments.items.properties.content.maxLength` | 6,700,000 | 1,000,000 | 2 |
| `design_document_write.properties.content.maxLength` | 2,097,152 | 1,000,000 | 3 |
| `mcp__rea__inspect_native_dispatch_metadata` 中的 `maxItems` | 未知，正文截断 | 10,000 | 0；另有 1 条明确上游错误 |

33 份完整正文独立计算的 SHA256 均与采集记录一致。两条包含客户端原文的样本 `req_01PzVztD7zJHBnZVmDyD2RFg`、`req_01fYhNrE2CENCgV4suBCPNNN` 显示，`drama_project_create.sourceText.maxLength=6000000` 在原始客户端 Schema 中已经存在，转换后继续保留。证据支持“未兼容后端上限”，不支持“转换器生成了这个超大数值”。

`maxItems` 案例为 F3 的 `req_01pSCmB96d6SWb9XZuqL3BZr`。上游明确写出 10,000 上限，但没有完整出站数值；不推断原值，更不把测试用的 10,001 写成现场值。

全部 34 条关联业务调用用户甲（#352）、分组 #249【自营】华强北kiro、Key #1192 华强北。F1–F5 均有发生，具体入口和号池账号别名按请求见 [error-records.csv](evidence/error-records.csv)。

## 根因与源码

现有规范化处理 JSON Schema 的类型、关键字、组合结构等，但对合法非负整数没有实施这两个后端上限。JSON Schema 自身允许较大的 `maxLength` 或 `maxItems`，后端接受的子集更窄。

- [现场 forced 转换器](https://github.com/2ue/kiro.rs/blob/f0dad674096d13552b1d33ecf90ec7da3bc0ab51/src/anthropic/converter/schema.rs#L655)：`normalize_validation_keywords`。
- [文档基线 main 转换器](https://github.com/2ue/kiro.rs/blob/40e3f0fd06915d9a4f8f4a3e98912a0915a6121b/src/anthropic/converter/schema.rs#L653)：同样没有处理上述数值上限。

工具 Schema 没有按后端能力转换，导致请求在选号并发送后才被确定性拒绝。换另一个账号通常不会改变这份 Schema；本窗口这些错误各只记录一次发送，也不应额外引入对相同正文的换号重试。

## 建议解决方案

优先在现有工具 Schema 兼容层处理已验证的后端限制，复用工具遍历和规范化流程：

1. 仅遍历真实 Schema 节点，包括 `properties`、`items`、`$defs`、组合子节点等。不要误改 `default`、`examples` 或用户参数中恰好同名的业务字段。
2. 对超出已知上限的 `maxLength`、`maxItems`，在兼容路径把最大值限制到该后端支持范围。保留原工具名、JSON 路径、原值、新值、后端和变更原因，便于诊断与回归。
3. 若收紧后与 `minLength` / `minItems` 等约束矛盾，明确返回具体工具和路径的参数错误；不降低最小值、不静默删除约束。组合约束不能安全判断时保持明确拒绝。
4. 没有声明上限时不新增限制；合法范围内数值不变。兼容路径和严格路径的策略应通过现有 profile 合同明确，不凭本文假定所有 profile 都应修改。
5. 不截断真实用户正文、文件或工具实参，不删除整个工具或绕过工具执行权限。

归一后的最大值比客户端原值更严格，会限制模型单次可生成的内容范围，需要在诊断中说明。后续业务真的需要超过后端单次能力时，应由工具协议分块或其他明确方案解决。

## 最小复现与验收

以下是从现场约束提炼的**合成最小 Schema**，不是原始请求全文，也没有经过真实上游重放：

```json
{
  "type": "object",
  "properties": {
    "content": { "type": "string", "maxLength": 1048576 }
  }
}
```

候选实现需在本地模拟后端中验证：超限约束被规范化后实际 wire 可接受，usage 记录修正信息；1000000、10000、缺失值及正常 Schema 不变。还需覆盖嵌套数组、引用、组合节点、矛盾最小值、非整数、examples 中同名字段及 main/forced 的现有工具映射。相同合成夹具同时覆盖 Haiku 与 Qwen 路径，避免将某个后端的限制无条件推广到所有模型。

当前状态：**已确认缺口，候选方案未实现，未声明修复测试通过。** 附件：[tool-schema-limits.json](evidence/tool-schema-limits.json)。
