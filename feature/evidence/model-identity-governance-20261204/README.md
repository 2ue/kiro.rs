# 模型身份与目录治理验证

2026-12-04，main 基线 `e2a6f898`，实现位于 `feat/model-identity-governance`。本记录不是发布完成声明。

- Claude canonical / Kiro wire 分离；精确身份不混淆日期和非 Claude 版本。
- 分订阅查询支持指定账号、倍率/窗口保存和 TSV/JSON 粘贴。
- 逐型号 listed 只影响发现；独立官方价格快照覆盖无账号和缺价。
- 定向 Rust 100 次执行全部通过；真实 PG 隔离 schema 的 identity 8 项及 capability 51 项通过；前端 115 项与生产构建通过。
- 模拟浏览器已核对指定账号、listed、TSV 保存 payload 与缺价视图。浏览器实际最小宽度 500px，无文档溢出；不声称完成 390px 验证。
- 真实上游未成功。forced 之前 7 目标请求均 403；Free 筛选 73 条鉴权拒绝，162 条未检查。无成功推理或思考输出证据。
- 本轮 Go 缓存、未用 Rust analyzer 缓存及取得 Cargo 锁后的旧 incremental 已清理；活跃构建、源码、数据库、账号和配置保留。可用磁盘从约 16GiB 恢复到 44GiB 以上（受其它任务影响波动）。

详见 [结构化验证](validation.json) 和 [模型治理](../../../docs/plantree/plans/admin-observability-routing-config/topics/model-catalog-governance.md)。

## 2026-12-05 补充边界

复核修复账号/库存 Admin 模型测试：返回 canonical ID，Kiro 请求体采用 resolution 的精确 wire ID。冷却与劣化键统一 canonical；读取 Redis 的旧点号/新横杠并存记录时按最长冷却保留、健康按最近错误与最长观察期合并，不因遍历顺序缩短封控。真实 PG 已覆盖目录 wire、listed 和三个 usage 字段历史查询。此补充等待本轮定向回归及发布专用工作树完整回归，不表示发布已完成。
