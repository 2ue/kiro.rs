# 社区优点吸收：模型目录诊断验证

日期：2026-12-03
功能合同：[同账号模型目录对比诊断](../../../docs/plantree/plans/rust-runtime-scheduler-stabilization/topics/model-access-diagnostics.md)。

## 当前状态

实现提交 `e28536e5`，测试夹具修正 `80e67b11`，质量修正 `34db03f3`；两个分支最终 Linux 全量质量门通过。发布由独立发布任务处理，发布实物证据另补。

已验证：

- UI TypeScript check、production build 通过，现有 Node 前端测试 109/109。
- [浏览器结果](browser-result.json)：账号诊断目录差异、手动查询、失败保留 last good、本次未知与历史缺失区分、环境/revision 变化、模型 ID 展开、390px 布局，8 项通过，page error 0。
- Rust 最终定向：3 项目录诊断（含真实 PostgreSQL）、5 项模型发现、负载工具相关 1 项通过。API Key unsupported / 无 profile、相同身份、显式空目录、null 非法目录、20 次分页预算及 last good 均覆盖。
- [双实例 HTTP 结果](http-result.json)：11 项通过，跨实例全局槽位返回 `[200, 200, 409]`；同账号冷却被拒不发 HTTP；客户端断开后仍持久化报告并释放槽位；账号配置前后完全相同；没有推理调用。
- [资源清理](cleanup.json)：自有服务停止、自有数据库删除、随机 prefix Redis 剩余键 0。冻结 macOS debug binary `sha256:1dcf26771052869f5b341c870e92bae86a74c027af4a2f446234a868de9d501b`，来源 `34db03f3`。

## 失败与复核

- 首轮编译遗漏路由导入，修正后重跑。新增 API Key 夹具未注册 CLI 端点导致初始化失败，`80e67b11` 修正，最终测试通过。
- 首个 Linux Clippy 超基线由目录重构的多余借用引起，`34db03f3` 去除；没有提高基线。
- 首次本地全量误用了活跃服务所在数据库，结果 `3289/4 failed/19 ignored`；另发现流式测试不允许合法 ping。改用全新随机 DB，并修正为跳过心跳检查首内容事件。
- 随后独立数据库本地全量 `3292 passed/1 failed/19 ignored`，仅原有汇总压缩测试在 5 秒恢复断言超时；未把这轮算通过。该测试最终精确隔离重跑通过，ping 测试及 3 个新诊断测试再次通过。完整平台质量以最终 Linux 两分支质量门为准。
- HTTP runner 首次用 Admin 导入短假 OAuth refresh token，被现有导入校验拒绝；该轮不算通过。runner 改为只向其刚创建的独立数据库写 fixture，再重启自有服务，最终 11 项通过。

## 复验

`feature/tests/model-access-diagnostics-http.py` 需要 `psycopg[binary]`、`redis`，必须显式设置绝对路径 `KIRO_RS_BINARY`、临时 `KIRO_MODEL_DIAGNOSTICS_ARTIFACT_ROOT`、loopback `KIRO_RS_TEST_POSTGRES_URL` / `KIRO_RS_TEST_REDIS_URL` 与两个 `_ISOLATED=1`。它只创建/删除自有 DB 和随机 Redis prefix，不构建，不清空共享 Redis，不访问生产。

## 边界

本轮只使用本地假上游、独立 PostgreSQL 测试 schema / 数据库与随机 Redis prefix；未操作生产账号，也未触碰另一 checkout 的 19023。账号报告只保存来源、模型 ID 和结构化结果，不存 token / profile ARN / 原始响应正文。

## Linux 完整质量门

| 分支 | 固定代码 SHA | 完整质量任务 | 两种 TLS Rust 结果 | Clippy | 前端 |
| --- | --- | --- | --- | --- | --- |
| main | `34db03f3d03ff3fdc4be8af1431eda5b3e021ade` | [47096711290](https://github.com/2ue/kiro.rs/actions/runs/47096711290) success | 每种 3293 passed / 0 failed / 19 ignored；loadtest 各31，时序10 | 744 ≤ 849 | UI109、UI/admin-ui 构建通过 |
| forced-main | `6d1c6c0b74f33d1c0a299138957605279beb446a` | [47096934930](https://github.com/2ue/kiro.rs/actions/runs/47096934930) success | 每种 3460 passed / 0 failed / 19 ignored；loadtest 各31，时序10 | 738 ≤ 849 | UI112、UI/admin-ui 构建通过 |

两种 TLS 的真实 PostgreSQL / Redis、三项新诊断用例、格式和 release 构建均通过。最终质量门没有放宽原 Clippy 基线。
