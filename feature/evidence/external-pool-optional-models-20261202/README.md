# 外部池省略模型列表导致页面崩溃修复

日期：2026-12-02。仅 main、forced-main。

## 根因与修复

后端 `src/external_pool.rs` 对空 `supported_models` 使用 `skip_serializing_if = "Vec::is_empty"`，因此没有模型限制的账号合法地省略 `supportedModels`。此前 TypeScript 将字段错误声明为必填，新列表搜索无条件展开导致 `supportedModels is not iterable`。

- 将 `ExternalPool.supportedModels` 声明为可选，反映实际响应。
- 搜索、模型匹配、不限模型筛选、模型候选列表统一用空数组回退。
- 缺失、null 和空数组保持“不限制模型”的现有语义，白名单／黑名单判断不变。

## 验证

- main、forced-main 生产构建（TypeScript + Vite）通过，各 108 项前端测试通过。
- 新增回归覆盖缺失／null／空模型列表、搜索、白名单／黑名单和不限模型筛选。
- 两分支浏览器采用省略 `supportedModels`、`routeRules`、`headerOverrides` 的后端响应形态，并混入 null 模型列表；验证初次卡片渲染、列表模式、搜索、模型筛选、编辑弹窗、390px 无横向溢出。运行错误 0。
- [main 浏览器结果](main-browser.json)、[forced 浏览器结果](forced-browser.json)、[复现脚本](browser-check.cjs)。Admin API 全部本地模拟，无真实账号、上游或数据库请求。
- 仅前端修复，Rust 与后端序列化协议不变；构建保留既有大 chunk 提示。

上一轮模拟数据始终显式带 `supportedModels: []`，未覆盖后端省略字段，导致验证遗漏；本轮以实际序列化约定补齐。
