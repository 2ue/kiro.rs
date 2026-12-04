# forced 多模型目标验证

日期：2026-12-04。基线 `forced-main` / `89f6f08a` / `0.0.291`。

## 实现

- 目标 ID 保留非 Claude 型号的版本点号，覆盖默认目标、模型族规则及单模型覆盖；Claude 目标仍兼容点号和横杠。
- “全部映射到”菜单增加 Qwen3-Coder-Next、DeepSeek 3.2、MiniMax M2.5 / M2.1、Haiku 5.5、GLM-4 / GLM-5；快捷选择以 Kiro 或手动目录匹配为准，单独的官方列表不能证明上游可用。
- 映射后目录解析与请求转换回归覆盖三种优先级，检查发送的 `modelId` 与目标一致。

## 已通过

- `pnpm -C ui build`（TypeScript + Vite）。
- `node --test ui/tests/*.test.ts`：115 passed / 0 failed。
- 生产 UI + 本地 mock API 浏览器：8 种全局目标切换、清空旧规则和覆盖、保存并刷新回读；MiniMax M2.5 单模型覆盖保存/回读；Haiku 5.5 只有官方记录时禁用快捷项；390px 无横向溢出、无页面错误。结果见 [browser-result.json](browser-result.json)。
- `git diff --check`。
- Rust 1.92.0：`feature/tests/run-cargo-scoped.sh forced-multi-model-targets -- bash -c 'rustup run 1.92.0 cargo fmt && rustup run 1.92.0 cargo test --locked --no-default-features forced -- --test-threads=2 && rustup run 1.92.0 cargo fmt --check'`，109 passed / 0 failed。新增测试覆盖 7 个候选目标、三种配置路径和精确上游 `modelId`。

## 验证边界

本轮没有调用真实模型，未运行完整双 TLS/release/真实存储发布门。19023 由另一 checkout 的既有会话实例占用，未停止或替换，未执行真实 CLI 冒烟；没有操作生产配置或导入账号。浏览器仅连接本轮 19054 mock API，无真实凭据；本轮 Vite 19053 与 mock 19054 已停止，端口已释放。

UI 和浏览器日志哈希见 [hashes.json](hashes.json)。需求及实现合同见 [topic](../../../docs/plantree/plans/rust-runtime-scheduler-stabilization/topics/forced-multi-model-targets.md)。
