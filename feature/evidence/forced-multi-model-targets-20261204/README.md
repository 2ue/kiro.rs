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

## 后续真实 Free 账号验证（2026-12-04）

用户授权使用项目根目录 JSON。共导入 15 个 Free API Key 账号（15 success / 0 skipped / 0 failed），11 个强制余额查询各返回 50 积分；筛选的 18 个不同 OAuth 样本未导入成功，错误为本地刷新协调拒绝和上游刷新 400/401。余额查询成功不能证明推理权限有效。

scoped Rust 1.92.0 离线构建新候选，SHA-256 `a9687c9d60ace10b81f19781182b2fbd3f56069b7cb93b3f03e8a7be1e9b5a4d`；target 实际约 1.08 GiB，已由 wrapper 删除。指定 19023 实例确认空闲后，顺序停旧候选并替换新候选，保持原端口、配置、PG 与 Redis，无第二个代理实例。

新候选真实目录查询仍返回 400。为验证可配置目标的请求路径，临时添加明确标识为手工的测试目录项，依次保存/回读 Qwen、DeepSeek、MiniMax M2.5/M2.1、GLM-5、Haiku 5.5、GLM-4 全局目标。7 次请求的外显型号均为 `claude-sonnet-4-5`，usage 的 `upstreamModel` 分别为精确目标，非 Claude 点号未损坏；7 次上游均返回 `403 AccessDeniedException / User is not authorized to make this call`，公开响应为 502。

此结果证明配置往返、映射目标传递和错误记录路径；不能证明账号实际支持对应型号，尤其不能把手工目录项视为 Haiku 5.5 / GLM-4 的上游可用性证据。9 个账号的预检推理同样为 403。Claude Code 2.1.280 隔离配置调用在 60 秒超时，未取得成功输出；thinking / tool / CLI success 均未计 PASS。脱敏请求 ID、目标与状态见 [real-free-validation.json](real-free-validation.json)。

完成后 15 个本轮账号删除成功，候选停止，运行时配置与旧模型目录按测试前快照恢复，原 binary 在 19023 重启。保留本轮 usage 作为失败证据；原有 usage 未删除或重算。无生产变更。凭据、私有配置备份、CLI 临时配置与原始日志在生成脱敏摘要后清理。
