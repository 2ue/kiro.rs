# 同账号模型目录对比诊断

Status: Implemented / validated / released
Date: 2026-12-03
Related: [社区调查](../../../../analysis/claude-model-loss-community-research-20261203.md)

## 目标与合同

吸收社区的目录来源对照、完整分页、保留 last good 做法。账号诊断增加显式 POST 查询和只读 GET 最近报告；同一调用上下文固定账号、token、Region、profile、客户端版本，对照 IDE `AI_EDITOR` 与 CLI `KIRO_CLI` 目录，不使用端点或 Region fallback，不发送推理。OAuth 的 CLI 目录仅作诊断探测，不放宽生产推理认证支持；API Key 不支持的 IDE 来源明确标记 unsupported。

只有完整分页成功才报告当前模型与 Claude 是否出现。错误、超时、非法/null 列表、分页环、预算耗尽均为 unknown，不能推断撤权。每来源保留最近一次成功目录及时间、环境签名和凭据 revision；历史结果不冒充本次成功。报告只存模型 ID、来源、Region、版本与结构化错误分类，不存 token、profile ARN、原始错误或响应正文。

手动诊断不改变账号 enabled、endpoint、model filter、健康状态、自动复核目录或全局模型能力。复用辅助并发 gate，跨实例 Redis 每账号 60 秒准入和全局双槽位；单报告最多 20 次目录 HTTP、两来源各 10 秒、整个工作 45 秒，失联时 fail closed。报告持久化到 credential_events，按账号及类型索引读取；保留成功快照，不扫描全部账号或 usage 表。

## 验收

- fake upstream 验证同 token、来源与分页、无 fallback、失败不返回部分目录、无推理发送。
- last good、环境变化、未知和明确空目录、错误脱敏的行为测试。
- PostgreSQL 报告读写与账号隔离；UI 类型构建及浏览器检查。
- scoped Cargo、现有模型发现回归；不触碰其他 checkout 的 19023 或生产配置。

## 社区吸收边界

CRC、异常帧、首语义输出前空流校验及有限换号已存在，继续复用统一空回策略和总发送预算。本项不叠加新重试，不把目录差异直接变成推理路由，也不承诺恢复上游已撤销的权限。

## 落地与验证

运行时代码 `e28536e5` / `34db03f3`，API Key 测试夹具 `80e67b11`。UI 构建和109项、浏览器8项、真实PG定向和双实例HTTP11项通过；最终Linux两分支完整质量门通过。本地全量失败与精确复核如实保存在[验证证据](../../../../../feature/evidence/model-access-diagnostics-20261203/README.md)，不冒充整轮通过。发布完成（main v0.0.279 / forced-v0.0.290），不自动部署生产。


## Release result

Released as main `v0.0.279` and forced `forced-v0.0.290`; both exact release commits passed full Linux gates. Distributed model diagnostics and HTTP behavior are validated with fake upstream/local isolated stores. See [release evidence](../../../../../feature/evidence/model-access-diagnostics-release-20261204/README.md) for the CI IDs, test counts, image index/platform digests, OCI labels and offline version checks. No production account was changed and this feature does not restore provider-revoked access.
