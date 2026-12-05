# B2 / B16 最终轮证据复核

**结论：B2 六阶段通过，B16 当前版与 v1.0.19 基线各六场通过；同 CLI、同受控上游的既定语义字段全部一致。** 本轮仅对已有文件完成326项核对，没有运行 Cargo、客户端、服务、数据库、网络或修改产品/oracle。G7总状态仍由主流程负责，不能由本报告推导通过。

候选二进制 SHA256：`96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7`。

B2真实服务配合隔离PG/Redis与本地协议mock：120项测量请求全部HTTP200且正文有效，每平台另有3项成功warmup；双向各1个held和2个queued请求在释放时取消。128项上游arrival均能归属132项下游请求，4项queued未进入上游，2项held以client_closed收尾。所有measurement marker均唯一，arrival时间差及p50/p95/p99逐项重算相符。

| 阶段 | 成功/请求 | arrival p95 ms | TTFB p95 ms | total p95 ms | 状态 |
|---|---:|---:|---:|---:|---|
| claude_baseline | 20/20 | 172.000 | 325.100 | 325.215 | PASS |
| claude_other_saturated | 20/20 | 57.000 | 213.531 | 213.758 | PASS |
| claude_recovery | 20/20 | 32.000 | 184.277 | 184.389 | PASS |
| gemini_baseline | 20/20 | 34.000 | 188.540 | 188.669 | PASS |
| gemini_other_saturated | 20/20 | 43.000 | 196.952 | 197.061 | PASS |
| gemini_recovery | 20/20 | 86.000 | 256.529 | 256.666 | PASS |

非baseline阶段全部满足原固定门槛：成功率至少0.99、比baseline下降不超过0.01，arrival/TTFB/total各自p95不超过同平台baseline×2+150ms。没有放宽门槛。

| 测量平台 | 占满平台 | 测量前连续饱和样本 | 测量期样本 | 占满状态 |
|---|---|---:|---:|---|
| claude | gemini | 3 | 19 | global=1 / queued=2 / inFlight=1 / account=1 / held=1 / upstreamActive=1 |
| gemini | claude | 3 | 22 | global=1 / queued=2 / inFlight=1 / account=1 / held=1 / upstreamActive=1 |

166条状态观测顺序有序；六阶段均观察到测量平台inflight。非饱和阶段的另一平台在全部采样中为0。最终连续3条观测两平台、上游active、held及pendingRedisReleases均为0；报告确认按配置分区drain并还原runtime，lifecycle清理6/6且候选SHA未变。观测是周期采样，不能扩大为采样间每个时刻的连续状态证明。

存储字段确认postgresEnabled=true、accepting=true，readyz的postgres/redis/redisRuntimeEvents全部true；observabilityRedisEnabled=false仅表示可选观测Redis关闭，不能把它写成业务Redis未启用。

B2第二次原始失败保留在`runtime/mixed-final_20261205_b-results/`：FAIL、1phase、24requests，Gemini held HTTP401、Gemini上游arrival0，cleanup6/6。诊断证据确认测试工具错误使用x-api-key导致调度前拒绝；最小修复按平台选Gemini的x-goog-api-key，原阈值和生产源码不变，工具8/8纯测试通过。之后c轮才是本报告的通过依据；b轮仍为FAIL。

| B16 场景 | 每版下游请求/usage行 | 每版attempt/上游调用 | 特征 |
|---|---:|---:|---|
| normal | 1/1 | 1/1 | JSON终态及usage |
| stream | 1/1 | 1/1 | 4条partial text |
| tools | 3/3 | 3/3 | 两个Read、3轮、配对累计0/1/2 |
| failover | 1/1 | 2/2 | 同一usage行500→200、两个不同pool |
| long_stream | 1/1 | 1/1 | 35条partial text，实际持续至少30秒 |
| disconnect | 2/2 | 2/2 | stream reset后nonstream恢复；两行usage保留 |

两版每场均为exit0、未超时、无client error、CLI JSON解析无丢失/溢出，原verdict PASS；每版9项下游request hash跨场互斥。逐场marker→capture request-id→精确admin查询关联完整，无missing ID、dropped event或无关推理；所有CLI assistant request-id均为capture子集。disconnect的assistant ID只对应恢复请求，该子集关系是预期行为。

tools的mock源码先验证两个Read工具ID、顺序、成功tool_result及实际夹具文本，再记录pairs=1/2；保留trace与CLI工具列表相符。failover的两attempt实际在同一usage行、不同pool，状态/action与mock账户hash逐项相符。long_stream实际mock持续：current 34073ms、baseline 34408ms。

两版实际CLI均为`2.1.280 (Claude Code)`，冻结文件、包内native、声明和前后SHA一致：`387a5c5dcdbb815085edf0baf79591f9d8894efe922bceaf3d75b1b08055229d`。同mock SHA：`506d3370b9e65518a9a7dba71f6331e77205247e16ce15300637cb7fc2255744`。代理mapped executable与相应冻结二进制匹配；baseline为明确旧schema和版本1.0.19，commit `6ed4599d6a5f862fdbd1c629693d2a0958e095b0`。

比较JSON绑定两个原报告SHA，本审计直接导入原比较器的纯semantics函数重新计算，六场各字段均相等、differences=[]。旧v1.0.19 usage不含platform字段（保留null），当前版明确为claude；这是既定比较字段以外的schema差异，没有把它写成所有JSON字节完全相同。

两版lifecycle均清理6/6：6个CLI及proxy/mock均alive=false、两端口释放、独占数据库删除、仅删除自有2项Redis key且foreign_deleted=0/remaining_db13=0、二进制SHA未变、owned目录删除。raw capture已随owned目录清除，本审计核验保留的capture摘要、计数、hash和关联证据，未声称重新逐seq解析已经删除的原始事件；也未另发数据库/端口探测。

本结果只覆盖相同真实Claude CLI与受控合成上游的既定六场语义，不证明真实上游、签名thinking、agents/MCP、一般行为或性能无回归。B15仍为42PASS/2FAIL；full与no-default正在由主流程收口，本报告不改其状态。

| 原证据 | 字节 | SHA256 |
|---|---:|---|
| `runtime/mixed-final_20261205_c-results/mixed_platform_isolation.json` | 171114 | `48059e2eeafa6028588b59a5b2df51871995140cccac53940f0d1321c90451f8` |
| `runtime/mixed-final_20261205_c-results/lifecycle.json` | 720 | `6b941a8778565ef92c59fb9a988f860e85aa32b8d5b0676fb7d7c01b5739127a` |
| `runtime/mixed-final_20261205_b-results/mixed_platform_isolation.json` | 70895 | `3a28f201758cdf90ef492c47afcba02d8da8b6c3de61c4cc5af99e7dcc2496a5` |
| `runtime/mixed-final_20261205_b-results/lifecycle.json` | 714 | `9076705c9bfba438beeeb66baa0c90b8eacd8af83155bb55902e3829aafaa116` |
| `b2-auth-fixture-diagnosis.json` | 2627 | `80a1b4ffa554e3e8f76ed5e81ad4df7685b4ce79afc60ad76880ec6f2877616f` |
| `runtime/claude-current-final-20261205-b/g7-claude-evidence-bwxdk22g/report.json` | 106375 | `3561ff14819a222eb5554fb0cf55a8105cccc82282beb0588f8e67b83012d137` |
| `runtime/claude-baseline-final-20261205-b/g7-claude-evidence-frchmmyb/report.json` | 104977 | `b421c982e52586cd0ba8500345e6f6ff4c50392eb136642d8363ec0b35a9d9d6` |
| `runtime/claude-comparison-final-20261205-b.json` | 26323 | `82e374706f36a61c6036b6b1b392dd9a9dc451b77d0ff0cf790a81464233eff3` |
