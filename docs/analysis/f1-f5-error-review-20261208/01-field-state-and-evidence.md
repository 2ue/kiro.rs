# 现场、统计口径与证据边界

返回[总报告](../f1-f5-error-review-20261208.md)。全部数字对应 2026-12-08 02:30–03:30 UTC 的冻结窗口；除明确说明外，本节不描述当前服务实时状态。

## 服务与配置

现场 F1/F5 使用 forced 0.0.318，F2/F3/F4 使用 forced 0.0.317。统计快照、历史就绪检查和选定配置见 [snapshot-summary.json](evidence/snapshot-summary.json)。文档准备时对照的 main 和 forced-main 提交见 [source-baselines.json](evidence/source-baselines.json)。不能用代码已经推送、镜像已经构建代替服务实际版本核验。

五个服务在取证时下列配置一致：

| 配置 | 值 | 在本轮分析中的意义 |
|---|---:|---|
| `credentialRetryMaxAttempts` | 16 | 凭据重试边界的一部分，不代表每次请求一定发送 16 次 |
| `inferenceUpstreamMaxAttempts` | 16 | 普通请求共享发送预算；WebSearch 可扩展该预算 |
| `kiroUpstreamStreamRetryMaxAttempts` | 14 | 首输出前流重试的配置上限 |
| `emptyResponsePolicy.scenarios.filtered_output.maxRetries` | 13 | 加首次发送共允许最多 14 次，仍受其他边界约束 |
| `streamPreOutputHoldSecs` | 180 | 配置层的首输出保护；不等于内部首工具 JSON 缓冲的 30 秒常量 |
| `kiroUpstreamResponseTimeoutSecs` | 180 | 上游响应超时 |
| `kiroUpstreamStreamIdleTimeoutSecs` | 180 | 上游流空闲超时 |
| `inferenceFirstOutputTimeoutSecs` / `streamFirstOutputTimeoutSecs` | 0 / 0 | 按各自配置语义解释，不能误写成“请求完全没有任何截止时间” |

图片配置存在差异：F1–F4 的 `imageProcessing.resizeEnabled=false`，F5 为 `true`；其余本次选出的压缩与安全下载配置一致。不能以“F1/F5 配置全相同”为前提解释图片错误，也不能据此解释全部工具或流错误。

`modelDrivenWebSearch` 在此次选定顶层字段中为 null，不能据此认定搜索被关闭。实际功能还受路由、请求形状与 forced 路径默认值影响。

## 全部非成功分类

| 分类 | 记录 | 已开始交付 | 未开始交付 | 交付字段未知 | 总发送预算消耗 |
|---|---:|---:|---:|---:|---:|
| 本轮不可用工具被过滤 | 91 | 8 | 83 | 0 | 1,223 |
| 下游连接断开 | 153 | 3 | 150 | 0 | 175 |
| 工具 Schema 上限拒绝 | 34 | 0 | 34 | 0 | 34 |
| 工具坏 JSON／不完整输入 | 22 | 22 | 0 | 0 | 22 |
| 上游超时 | 108 | 102 | 6 | 0 | 112 |
| 上游请求体超限 | 3 | 0 | 3 | 0 | 6 |
| 上游明确拒答 | 1 | 1 | 0 | 0 | 1 |
| 流读取错误 | 4 | 4 | 0 | 0 | 4 |
| 图片入口拒绝 | 2 | 0 | 0 | 2 | 0 |
| 外接上游错误事件 | 1 | 0 | 1 | 0 | 16 |
| WebSearch 后续模型调用失败 | 4 | 0 | 4 | 0 | 108 |
| 合计 | **423** | **140** | **281** | **2** | **1,701** |

总发送预算消耗拆为本地模型 1,604 次、MCP 96 次、外接 1 次。计数依据是 `latencyTrace.inferenceAttempts`，诊断 attempt 数量不能直接相加作为物理请求数。同一次物理调用可能附带多个诊断动作；不同阶段的 attempt 也可能都从 1 开始。

两条入口拒绝没有进入模型发送阶段，缺失交付字段按未知保存，没有补成 false。`downstreamCommitted`、输出 token 和错误状态分别保存，不用其中任一字段单独判断业务成功。

## 用户、分组与入口

| 用户 | 中文别名 | 分组 | Key | 精确关联记录 |
|---|---|---|---|---:|
| #352 | 业务调用用户甲 | #249【自营】华强北kiro | #1192 华强北 | 233 |
| #835 | 业务调用用户乙 | #249【自营】华强北kiro | #1282 A | 25 |
| #837 | 业务调用用户丙 | #249【自营】华强北kiro | #1284 0025 | 8 |
| #83 | 业务调用用户丁 | #249【自营】华强北kiro | #1208 ttt | 4 |

别名仅用于仓库脱敏展示，不能当作用户实际姓名。每条记录的 Key 原名称、入口和账号别名见 [error-records.csv](evidence/error-records.csv)；未知身份维持未知。这是错误兼容诊断名单，不是风险用户名单。

| 服务 | B 侧入口 |
|---|---|
| F1 | #2378 kiro-f1-huaqiang |
| F2 | #2389 kiro-f2-huaqiang |
| F3 | #2390 kiro-f3-huaqiang |
| F4 | #2445 kiro-f4-huaqiang |
| F5 | #2543 kiro-f5-huaqiang |

身份关联只使用精确 upstream request ID 桥。号池凭据是出站账号，不是调用用户；CSV 将两者分列，诊断尝试中的每个凭据都带稳定服务内名称。

## 原文覆盖与监控历史

本轮拿到 34 条工具格式诊断：33 条保有完整出站正文并校验 SHA256，1 条正文截断。两条 Schema 案例同时有完整客户端入口与出站数据，可比较原始约束是否由转换器引入。

从既有原生抓包索引找到 9 条与这批非成功记录重合的片段，其中 4 条包含 `client_request`。其中一条完整结构化输出失败用于独立重组工具输入。其他仅捕获终态或后半段的片段，不能充当请求全程证据。

03:35 UTC 的磁盘可用空间约 191.3 GiB，低于既有 200 GiB 原生抓包启动阈值，当轮没有启动新的原生采样。这没有证明日志或 usage 采集停止，也不能把采样写成全量抓包。

03:44 UTC 的历史收据显示 F1/F5 观察器、两分钟复核 timer 和 F2–F4 观察器当时均运行，F1/F5 采集错误数为 0。该事实固定在 [historical-monitor-state.json](evidence/historical-monitor-state.json)，不是文档阅读时的运行保证。

## 私有原始证据的定位

原机目录：`/root/ops/f1-f5-error-review-20261208T0330Z/`。

| 原始文件 | 内容 | 仓库中的对应材料 |
|---|---|---|
| `forced-N-errors.private.json` | 完整 usage、错误元数据、精确 B 身份桥与号池诊断链 | 脱敏 `error-records.json` 和 CSV |
| `forced-N-summary.private.json` | 统计、版本、就绪与选定配置 | `snapshot-summary.json` |
| `tool-schema-wire-evidence/` | 33 份完整工具诊断正文 | `tool-schema-limits.json` 的路径、数值和原正文哈希 |
| `forced-1-req_01pQUP96oQ8GsA1Yaj2YqVcS-native.private.jsonl` | 结构化输出完整事件片段 | `structured-output.json` |
| `websearch-matching-app-logs.private.jsonl` | 四条精确请求的应用日志 | `websearch-budget.json` 的时间线 |
| `filtered-output-successful-recovery.private.json` | 最终 success 的恢复次数分布 | `filtered-output-recovery.json` |

完整文件名和哈希见 [private-source-sha256.json](evidence/private-source-sha256.json)。仓库证据与原始证据分别校验，不能因为脱敏导出的哈希不同就声称原始正文被修改。
