# A13 v3：按入口 request ID 完整关联 usage

本目录从冻结 v2 独立复制，未改 v2、原 S2/S3 报告或仓库。候选未执行 Cargo、服务、CLI 推理、数据库命令；动态状态为 `NOT_RUN`。

## 已确认的 v2 串场

`/tmp/platform-refactor-r9-cli-evidence-glaebcz8/report.json` 中 normal 等五场通过、failover 失败，但 usage 采集有额外缺陷：tools 的受控上游完成三请求，附带 usage 仅一条；failover 附带两条前场 tools 延迟记录；long_stream 又附带 failover 的 500→200 记录。根因是每场 `seen_ids` 加“任意 new record 即 break”，不能证明归属或完整性。只读对照见 `v2-cross-case-diagnosis.json`，原报告及其 verdict 完整保留。

## 关联方法与源码依据

每场 CLI 开始前，在**本 runner 创建的实例**上启动现有 diagnostics capture，`includeSecrets=false`、16 MiB/10000 events/240s 限额。capture 目录显式设置为 owned 临时目录下的 `capture`；不使用默认 repo 日志目录。CLI 退出后在 finally 停止 capture，stop API 等待写线程 join 和刷盘。要求同 session、状态 stopped、stopReason=admin_stop、droppedEvents=0，解析完整 JSONL 后要求连续且唯一 seq，事件数与停止状态完全一致。

`client_request` 事件在 dispatch 前同时保存生成的 proxy requestId、endpoint 和 rawBody。v3 只用该场随机 marker 匹配 `/cc/v1/messages` 的 rawBody，得到入口请求 ID 全集；发现无本场 marker 的推理直接失败。它不以 createdAt、模型、token 数量或“看起来相似”的账号来猜归属。当前源码和 1.0.19 均存在相同采集与管理 API；路径/hash/职责见 `usage-association-source-evidence.json`。

随后逐 ID 查询 `/api/admin/usage-records?requestId=...&limit=2`，保留原 15 秒轮询界限，必须等全集每个 ID 都得到**恰好一条**同 ID、endpoint、stream 记录。外场记录、重复记录或缺失行均失败，不能看到第一条就结束。原始 ID 只在内存中关联；保存的查询诊断和报告使用 ID 的 SHA-256。tools 三请求与 disconnect 的断流请求、非流恢复都被完整枚举。

CLI 内嵌源码确认 assistant 事件在存在 internal requestId 时携带 `request_id`。v3 额外保存这些 ID 的 hash，要求是 capture 全集的子集；它只是交叉核对，因为流错误或恢复前的请求可能没有完整 assistant 终态，不能单靠成功 assistant 事件宣称请求全集。

还要求关联记录 externalAttempts 的数量、HTTP 状态多重集、账号名 hash 多重集与本场 mock trace 完全一致。原 failover 断言原样保留：**同一 usage 记录**必须同时含 500 与 200，并跨两个不同 pool；多个单独请求不能拼接证明。六场 `verdict`、`inspect_output` AST、mock 字节、CLI 命令/超时、route/account/runtime 策略、资源端口及六项清理不变。

capture 原始事件、manifest 和 zip 仅存在 owned 临时目录，沿原 finally 删除整个目录；证据只保存 hash/计数/停止状态/关联 ID hash，不新增正文留存。异常仍执行原独立六项清理。capture 增加本地观测开销，因此此六场仍仅证明受控协议兼容，不用于性能无回归结论。

## 执行方式

主代理确认前次资源清理后，使用同一个冻结 native CLI 实体和本候选串行跑当前/1.0.19：

```bash
python3 /tmp/platform-refactor-r9-cli-parser-v3-candidate/run_owned_instance.py \
  --binary /ABSOLUTE/FROZEN/CURRENT_PROXY \
  --sha256 CURRENT_PROXY_SHA256 \
  --api-schema platform-refactor \
  --cli /ABSOLUTE/FROZEN/CLAUDE_NATIVE \
  --cli-sha256 CLAUDE_NATIVE_SHA256

python3 /tmp/platform-refactor-r9-cli-parser-v3-candidate/run_owned_instance.py \
  --binary /ABSOLUTE/FROZEN/BASELINE_PROXY \
  --sha256 BASELINE_PROXY_SHA256 \
  --api-schema claude-v1.0.19 \
  --cli /ABSOLUTE/FROZEN/CLAUDE_NATIVE \
  --cli-sha256 CLAUDE_NATIVE_SHA256
```

CLI native 来源验证沿 v2：实体 hash 匹配本地 package 只读证据，版本精确 `2.1.280 (Claude Code)`，六场前、每场前及最终 hash 校验；不能把 Volta shim hash 当作实体。两次完整六场、每场 `proxy_usage_association.complete=true`、cleanup 均通过后才使用本目录 comparator 输出真实差异。旧 v2 报告因没有完整关联证据不能混入比较。

自检包括 compact/pretty JSON 与损坏输入、来源校验、跨场/延迟/遗漏/重复 usage、tools 多请求、failover 单请求 attempts、disconnect 双请求、capture 丢失/错 session/错 marker/越界路径。原17项加新增61项纯 fixture通过；Python AST/help、Node syntax通过。精确 v2→v3 diff 在 `candidate.patch`；所有文件冻结 hash 在 `manifest.json`。
