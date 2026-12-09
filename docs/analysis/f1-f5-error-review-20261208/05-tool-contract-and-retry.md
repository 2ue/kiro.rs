# FERR-04：本轮工具契约、过滤与重试

返回[总报告](../f1-f5-error-review-20261208.md)。本节区分工具权限和输出协议错误，不做请求内容风险审核或规则更新。

## 本地过滤的来源

91 条最终失败的 detail 为 `upstream_tool_output_filtered`，对应 metadata 中的错误 code 为 `local_tool_output_filtered`，包含 `local_output_filter`、`local:tool_output_filtered`、`upstream:tool_constraint_violation` 标签。含义是模型只生成了本轮不可用的工具，应用本轮工具约束后没有剩余可交付内容。

[源码定义](https://github.com/2ue/kiro.rs/blob/f0dad674096d13552b1d33ecf90ec7da3bc0ab51/src/anthropic/tool_use_policy.rs#L15) 明确这是工具输出协议问题，不是账号或内容政策拒绝。上游返回工具后由本地 gate 判定可用性，所以不能因为 detail 带 `upstream` 就写成上游明确 CYBER。

本窗口 83 条未交付、8 条已交付，累计消耗 1,223 次本地模型发送。按最终 `droppedToolUses` 统计：

| 被过滤名称 | 涉及记录数 |
|---|---:|
| `run_shell_command` | 57 |
| `WebSearch` | 16 |
| `Todo` | 14 |
| `TodoWrite` | 5 |
| `SendMessage` | 3 |
| `Bash` | 1 |

同一请求可以出现多个名称，不能将这列相加当成独立请求数。以上是终态诊断，不等于每次重试的完整工具序列。

## 为什么不能统一减少重试

按同一窗口筛选 `status=success`，并且 `errorMetadata.upstreamRetryAttempts` 包含过滤原因，得到以下发送预算分布：

| 请求总发送数 | 最终 success 记录 |
|---|---:|
| 2 | 52 |
| 3 | 13 |
| 4 | 4 |
| 5 | 4 |
| 6 | 3 |
| 8 | 1 |
| 9 | 1 |
| 12 | 2 |
| 合计 | **80** |

来源：[filtered-output-recovery.json](evidence/filtered-output-recovery.json)。这说明少量重试的统一上限可能截断现有恢复路径；不说明这 80 条最后的工具都由客户端成功执行，也不说明所有后续发送只由过滤一种原因产生。

[现有重试代码](https://github.com/2ue/kiro.rs/blob/40e3f0fd06915d9a4f8f4a3e98912a0915a6121b/src/anthropic/handlers.rs#L232) 特别保留了配置次数和共享预算，避免隐藏的一次重试上限使大 Fast 区域无法溢出到普通账号。此合同需要保持。

## 应核对的请求范围

每条可修复判断至少需要当前 `tools`、`tool_choice`、历史 tool_use/tool_result、延迟工具加载证据、实际 wire 工具定义、工具名恢复映射、被过滤结果和下游交付阶段。

历史曾出现某工具，不等于本轮仍授权调用；也不能因当前顶层列表没有该名称就直接认定客户端协议无效。客户端可能有可验证的延迟加载或内置工具协议，需检查是否已合法加载、转换是否遗漏、服务是否前后轮处理不一致。

`ToolSearch`、客户端工具 `WebSearch`、原生 hosted `web_search` 是不同入口。原生搜索预算修复不能自动解决客户端工具名称被拦的问题；也不能通过任意开放未知工具解决原生 MCP 故障。

## 改进方向及不变量

- 对有证据支持的延迟加载和名称恢复做兼容；别名映射必须检查当前真实 schema，不能看到 `run_shell_command` 就强行改成 `Bash`。
- 明确当前可调用工具集合、历史占位和内部工具的职责，验证历史占位不会既诱导模型调用、又在输出阶段持续被拒。
- 重试前修复工具合同或提示只影响本轮实际可调用范围，不把历史工具提升成新权限。不恢复已经被后续正文裁剪合法移除的旧内容。
- 重复失败应按工具名、工具集合及有效正文指纹聚合，再对比成功恢复分布评估策略；不能仅因“正文没变”就判断随机生成重试必然无效。
- 维持 Fast 优先、正常账号后备、账号启停和请求总预算；工具内容错误不应自动冷却或禁用正常账号。
- 已开始交付的请求继续返回准确错误，不透明重发已经交付的内容，不伪造空成功。

当前状态：**存在可改进的协议契约方向；这 91 条没有完整逐条 body 闭环，不能把其中所有失败都归责于某个映射缺陷，也没有在本次提交中放行任何工具。**
