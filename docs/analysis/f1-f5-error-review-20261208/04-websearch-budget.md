# FERR-03：WebSearch 搜索耗尽共享发送预算

返回[总报告](../f1-f5-error-review-20261208.md)。本节处理模型驱动原生搜索中的预算问题；客户端 `WebSearch` 名称被本轮工具策略过滤属于另一个问题，见[工具契约分析](05-tool-contract-and-retry.md)。

## 四条现场请求

全部来自 F5，用户 #352 业务调用用户甲，分组 #249【自营】华强北kiro，Key #1192 华强北，入口 #2543 kiro-f5-huaqiang。

| 请求 | 最终号池账号 | 模型发送 | MCP 发送 | 总消耗 / 上限 | 耗时秒 |
|---|---|---:|---:|---|---:|
| `req_012aDoouPudqFQnGcmhAvWqQ` | #2614 F5号池账号02614 | 5 | 22 | 27 / 27 | 46.191 |
| `req_01orEkoWPLXtXMLR3aCimQfW` | #2649 F5号池账号02649 | 4 | 23 | 27 / 27 | 37.649 |
| `req_01CerxFMsnqekXBdfxXg3dnN` | #2595 F5号池账号02595 | 5 | 22 | 27 / 27 | 35.887 |
| `req_011i7K79enEuPyMBZGAw7FsA` | #2626 F5号池账号02626 | 5 | 22 | 27 / 27 | 38.773 |
| 合计 | — | **19** | **89** | **108** | — |

usage 中 `exhausted=true`，终态为 `websearch_model_call_failed`，`downstreamCommitted=false`。27 是共享发送预算消耗，不能说成“27 次模型生成”或“27 次相同正文重试”。字段拆分依据见 [websearch-budget.json](evidence/websearch-budget.json)。

## 精确日志闭环

以 `req_01CerxFMsnqekXBdfxXg3dnN` 为例：

| UTC 时间 | 日志事实 |
|---|---|
| 03:13:13.829627 | 模型调用响应头 200 |
| 03:13:22.239372 | 模型调用响应头 200 |
| 03:13:27.818751 | 模型调用响应头 200 |
| 03:13:34.778685 | 模型调用响应头 200 |
| 03:13:43.329296 | 模型调用响应头 200 |
| 03:13:43.590245 | `model-driven WebSearch search failed`，内部原因 `websearch_mcp_upstream_error` |
| 03:13:43.591827 | `local inference routing limit reached`，后续发送被本地预算拒绝 |

另外三条也有相同顺序的精确 requestId 事件。仓库保留事件类别和时间，原始日志仍在私有证据中。200 这里只证明响应头状态，不能推断每轮结果一定完整、每次 MCP 都成功或最终用户已拿到答案。

## 根因与未知部分

模型驱动搜索按最大搜索次数扩大请求的共享发送预算，模型调用和 MCP 都使用该预算。每次逻辑搜索还可能发生实际网络重试，因此“每次搜索一次 MCP 加一次模型”的名义预算估计不能保证最后一轮回答仍有额度。

- [现场 forced 的预算扩展](https://github.com/2ue/kiro.rs/blob/f0dad674096d13552b1d33ecf90ec7da3bc0ab51/src/anthropic/handlers/model_driven_websearch.rs#L259)。
- [现场 forced 将共享预算传入 MCP](https://github.com/2ue/kiro.rs/blob/f0dad674096d13552b1d33ecf90ec7da3bc0ab51/src/anthropic/websearch.rs#L1547)。
- [文档基线 main 的对应预算路径](https://github.com/2ue/kiro.rs/blob/40e3f0fd06915d9a4f8f4a3e98912a0915a6121b/src/anthropic/handlers/model_driven_websearch.rs#L265)。

四条记录已证实**最终后续调用因预算耗尽而未发送**。没有完整 MCP 响应正文，`websearch_mcp_upstream_error` 不能进一步归因为权限、封控或限流；底层搜索故障与本地最终预算故障需要分别记录。

## 建议解决方案

1. 保留全请求发送硬上限，为最终回答调用显式预留至少一次可发送机会；预算状态应在真正发送时原子消费，避免并发检查后的超额发送。
2. 每个逻辑搜索及搜索重试遵守局部额度，不能透支回答预留部分。达到搜索边界后停止新增搜索，把成功结果、失败状态和可用引用交给最后一轮模型。
3. 没有搜索结果时明确搜索不可用。模型可以基于已有上下文作答，但不能虚构已搜索、捏造引用或把失败结果冒充成功网页。
4. 持久化搜索失败阶段、MCP 类型化原因、模型/MCP 实际发送数和最终回答是否因预留边界而被保护；公开错误仍明确说明是搜索失败还是后续回答失败。
5. 保持 Fast 超级优先、账号启停和既有路由语义。通过预算分配解决本问题，不额外提高全局重试数或改变账号调度顺序。

这里的“预留”是一次发送机会，不保证该模型调用一定成功。预留数量、模型重试的局部上限及结果选择须在候选实现中明确，不把方案描述写成线上已有配置。

## 验收条件

模拟 MCP 连续失败直至搜索局部额度耗尽，仍能观察到最后一轮回答调用；共享总上限不被突破。覆盖多搜索、MCP 多次重试、部分成功结果、零结果、取消、客户端工具混用、流式/非流式，以及 main/forced 的既有搜索入口。保留上游真实错误时，不把任意 4xx 改为成功。

当前状态：**最终预算耗尽已确认，候选修复未实现；底层 MCP 失败原因未知。**
