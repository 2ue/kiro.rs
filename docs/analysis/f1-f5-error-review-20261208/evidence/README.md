# 证据附件与校验说明

返回[总报告](../../f1-f5-error-review-20261208.md)。这些文件来自 2026-12-08 02:30–03:30 UTC 的冻结取证窗口。字段为诊断白名单提取，保留请求 ID 与稳定脱敏名称用于关联，原始会话正文、邮箱、IP、密钥、认证头和账号凭据不在本目录中。

## 文件索引

| 文件 | 内容 |
|---|---|
| [snapshot-summary.json](snapshot-summary.json) | 五服务版本、状态统计、分类、历史就绪、选定配置、身份计数 |
| [error-records.json](error-records.json) | 全部 423 条非成功记录；精确身份别名、错误阶段、实际发送和诊断账号链 |
| [error-records.csv](error-records.csv) | 同一批记录的可筛选中文表格；用户、分组、Key、入口与账号都提供名称 |
| [tool-schema-limits.json](tool-schema-limits.json) | 34 条 Schema 错误的正文覆盖、已知超限路径和哈希，含两条 client/wire 对照 |
| [structured-output.json](structured-output.json) | 一条完整原始流的事件时间、字段、工具输入字节数/哈希及独立 JSON 解析结果 |
| [websearch-budget.json](websearch-budget.json) | 四条模型驱动搜索的模型/MCP 发送分账和精确日志时间线 |
| [filtered-output-recovery.json](filtered-output-recovery.json) | 同窗口 80 条最终 success 的恢复次数分布和筛选口径 |
| [historical-monitor-state.json](historical-monitor-state.json) | 03:44 UTC 前后的历史运行读回，不能当作现在仍在运行的证明 |
| [source-baselines.json](source-baselines.json) | 现场版本、归档时 main/forced 基线和源码核对范围 |
| [private-source-sha256.json](private-source-sha256.json) | 原机私有证据的 60 个文件名及 SHA256；不包含其正文 |
| [SHA256SUMS](SHA256SUMS) | 本目录已提交附件的校验值 |
| [verify_evidence.py](verify_evidence.py) | 无网络的附件校验与统计、关联一致性复核 |

## 身份口径

`userName` 是“业务调用用户甲”等固定中文别名，`credentialName` 是“F1号池账号08154”等服务内稳定别名。`groupName`、`keyName`、`entryAccountName` 保留不含凭据的业务名称。ID 与名称同时保留，避免混淆调用用户、B 侧入口和出站号池凭据。

153 条未知身份记录在 JSON 中为 `association=unknown`、空 identities；CSV 为“未知”。不猜测用户归属，也不使用此前同账号请求的用户名填充。

`attempts` 是诊断动作，不是物理发送明细；物理发送预算统计只取 `actual` 的 `consumed`、`localAttempts`、`mcpAttempts`、`externalAttempts`。JSON 的 null 和 CSV 空值代表原字段缺失，不等于 0 或 false。

## 原始文件与复核

原机私有证据位于 `private-source-sha256.json` 声明的目录；文件哈希可在该机逐一验证。仓库导出时只选取问题定位需要的字段，不能用附件代替完整原始请求进行参数重放，也不能声称每一条错误都有完整抓包。

在仓库根目录执行：

```sh
python3 docs/analysis/f1-f5-error-review-20261208/evidence/verify_evidence.py
```

校验器检查附件 SHA256、记录去重、CSV/JSON 对齐、分类总数、服务统计、身份名称、真实发送分账、33 条完整 Schema、1 条结构化输出闭环和 4 条预算耗尽事件。它也检查邮箱、IP 和私有字段名是否误入附件。校验通过只证明此归档自身一致，**不代表三个候选修复已经通过程序测试**。
