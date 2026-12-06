# 请求终态、手续费与结算 owner 清单

本清单针对 Explicit 全局作用域；Legacy 维持原方向与既有账单替换合同。手续费的可信原文匹配独立于内容规则 Off/Observe/Block，撤销源拒答的对外投影资格不会删除已发生的匹配、源429原文或一次费用。`begin_retry_dispatch`在决定接入下一调度阶段时清terminal/临时charge，不等成功reserve，也不消耗物理发送预算。

| 入口/出口 | 终态资格与归属 | 对应验证 |
| --- | --- | --- |
| 初次入口 JSON/兼容/规则校验，尚无真实send | 原入口拒绝统计与采样；没有源费用或跨池交接 | 完整entry/model/effort/缺失user/兼容回归 |
| raw外部preflight真实失败，决定继续本地 | `ContinueWithLocalRescue`立即begin_retry_dispatch；保留source暂存，不落账 | raw_technical_rescue_pre_usage_errors、technical_rescue_fee_uses_final_target_raw |
| raw→Local typed DTO parse失败 | Attribution以Weak绑定同budget；真实source之后的拒绝暂存为同一业务，顶层实际400决定public status/type/message与requestID | 新metadata.user_id为数字的真实E429→parse400，fee on/off、stream/non |
| 图片/文件/media预处理失败 | 相同Attribution/顶层终态协议，不允许源拒答把400改200 | 新unsupported_media与oversized_image（请求图片超过4MiB）均由fake upstream明确接受原业务50MiB体积并返回真实429，随后本地400；不改变生产图片规则 |
| thinking/route/payload/cache/model/body转换等usage context之前返回 | 有归因则替换请求内暂存；没有归因的早退也由顶层actual Response投影兜底 | 静态逐出口检查；完整既有conversion/payload/route回归 |
| 本地maybe_fail_fast、首输出/dispatch deadline已过 | wrapper进入deadline检查前begin_retry_dispatch；目标技术错误是终态 | 预算1/4唯一候选0send与queue/cancel组合、deadline单测 |
| provider API/MCP入口预算0直接返回 | 函数入口先clear，再检查max_retries；不依赖while或reserve | 0send预算组合、MCP shared budget既有回归 |
| 同一次provider内选下个账号、账号撤销重选 | 每次开始新调度前clear，selected fence仍校验实时权限；撤销不计send/health failure | API/MCP/signature revocation与同侧第三账号 |
| 本地普通pre-output body/status retry | 只保留源attempt snapshot，旧guard complete；下一wrapper负责clear与最终context | 合法502流式第3次真实send保留、model access→429/502 |
| 外部同池/跨池/兼容重试实际send | reserve清旧terminal，最终外部技术失败先暂存；真正使用的最后原文才能重建terminal | 0/1同池重试、原文marker provenance、完整external回归 |
| 本地→外部普通技术fallback或最后本地rescue | 外部forward/本地rescue wrapper在队列/headers/deadline前clear；最终target owner结算 | E429→Lsuccess fee on/off真实KeyLimiter；queue满/取消0send |
| 风险 A→B | typed交接drop source lease/body→begin_risk_handoff；源证据只进bounded sourceEvidence，锁B不回A | 双向fee14组合、target429/502/stream_error、不回流 |
| 已公开headers/start/ping或已有工具副作用 | 不再跨池重放；留在已提交通道处理终态，正常body guard结算 | earlycommit/late-model/MCP replayunsafe与真实start-only |
| raw外部快照/选池/queue/headers之前取消 | 外部pre-response guards共享归因，准确区分selected_not_sent与真实send，atomic final claim | raw E header cancel含显式EarlyCommit共6实例，pool id/name、L1E1计数、lease释放 |
| Local排队/headers取消 | LocalPreResponseUsageGuard；源external attempts从暂存合并，当前预算写入最终记录 | 真实E429→L queue/cancel，源429/raw与一次KeyLimiter |
| 目标尚无guard的交接缝隙取消 | budget Drop暂存兜底，更新当前snapshot；已有final则不再写 | 静态Drop审查；相关取消组合 |
| 成功JSON | target同步record拥有final，源暂存不再入sink | fee on/off、raw非零+fee、wire/record/真实Redis增量 |
| 成功SSE | 以实际Response Content-Type辨认body owner；入口不flush旧source，body完成/取消才结算 | fee disabled对照、progress不冻结raw、final usage与KeyLimiter |
| 目标usage context之前的失败Response | 顶层只在尚无final且已有reschedule暂存时提取实际公开status/type/message、统一requestID；保留Retry-After与源attempt，不把外部原文投给用户 | 新raw parse/media12组合；尚需最终同hash完整收据 |
| 所有账单出口 | Explicit统一atomic once；任何中间暂存不接触UsageRecorder/PG/Redis/KeyLimiter；Legacy原替换保持 | 真实Redis Tokens/正价CostUsd delta ==最终单行；不能用同ID单行当一次扣量证明 |

最新代码与测试门禁必须有同一源码指纹。v3的完整测试/Clippy仅证明6e3c22版本；新增raw入口统一owner补丁之后需要重新冻结并完成门禁，不能沿用旧全绿当最新放行。
