# A13 最终受控客户端对照

当前候选与 claude-v1.0.19 使用同一冻结 native Claude Code 2.1.280、同一 mock 字节及串行隔离资源，六场全部 PASS，每场 proxy_usage_association.complete=true；两组六清理全部通过。比较器记录的全部语义字段相同，见 [comparison.json](comparison.json)。不据此推断真实上游、签名 thinking、Gemini 账号、所有行为或性能无回归。

| 场景 | 当前 / 1.0.19 | 入口请求 / usage / 上游attempt |
|---|---|---|
| normal | PASS / PASS | 1 / 1 / 1 |
| stream | PASS / PASS | 1 / 1 / 1 |
| tools | PASS / PASS | 3 / 3 / 3 |
| failover | PASS / PASS | 1 / 1 / 2；同一usage跨两账号500→200 |
| long_stream | PASS / PASS | 1 / 1 / 1；原30秒门槛保持 |
| disconnect | PASS / PASS | 2 / 2 / 2；流断开后CLI非流恢复 |

逐场capture通过本场marker枚举入口请求ID全集，要求无丢事件、连续序号、状态计数一致；逐ID精确查询全部usage并核attempt数量、状态、账号。原始capture与日志位于owned目录，最终全部删除，报告仅留脱敏诊断/hash。原S1、S2和v2失败报告保留在上层，未追溯改判。

[summary.json](summary.json)汇总来源、数量与资源；[current-report.json](current-report.json)和[baseline-report.json](baseline-report.json)保完整脱敏报告；[baseline-binary-manifest.json](baseline-binary-manifest.json)记录旧tag解引用commit、单次构建及源码SHA；tools目录保冻结runner、来源与纯fixture自检。独立静态审阅为动态执行前快照，动态事实以两报告为准。

15秒是原usage轮询deadline；每个HTTP有独立10秒timeout，多ID串行，因此不宣称严格15秒墙钟上限。Capture有观测开销，本组不用作性能对照。机器时钟与环境日期不一致，原报告时间保持，不重写运行日期。

工具原diff以`tools/candidate.patch.gz`保留，解压后SHA与原冻结manifest的candidate.patch完全相同；原manifest不改。该压缩只解决Git把diff空行上下文当尾空白的问题，不改工具或动态证据。
