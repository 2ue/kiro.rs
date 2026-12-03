# 社区优点吸收：模型目录诊断验证

日期：2026-12-03
功能合同：[同账号模型目录对比诊断](../../../docs/plantree/plans/rust-runtime-scheduler-stabilization/topics/model-access-diagnostics.md)。

## 当前状态

实现已接入 main，双 TLS 全量 Rust 与双实例 HTTP 存储验证执行中；未完成的项目不计通过。

已验证：

- UI TypeScript check、production build 通过，现有 Node 前端测试 109/109。
- [浏览器结果](browser-result.json)：账号诊断目录差异、手动查询、失败保留 last good、本次未知与历史缺失区分、环境/revision 变化、模型 ID 展开、390px 布局，8 项通过，page error 0。
- 首轮 scoped 编译因遗漏路由导入失败，该轮不计通过；补齐后重新编译，三个定向模型诊断测试通过，真实 PostgreSQL 正文已执行。后续源码还需最终全量验证。

## 边界

本轮只使用本地假上游、独立 PostgreSQL 测试 schema / 数据库与随机 Redis prefix；未操作生产账号，也未触碰另一 checkout 的 19023。账号报告只保存来源、模型 ID 和结构化结果，不存 token / profile ARN / 原始响应正文。
