# 库存推送进度与代理并发验证

日期：2026-12-02。范围：main `d7087b2a`、forced-main `804e66a0` 上未提交工作区；claude-main 不修改。

实现与需求边界：[库存推送主题](../../../docs/plantree/plans/admin-observability-routing-config/topics/inventory-quick-push.md)。

## 结果

| 验证 | main | forced-main |
| --- | --- | --- |
| TypeScript + Vite 生产构建 | 通过 | 通过 |
| 前端测试 | 107/107 | 107/107 |
| 浏览器模拟 NDJSON | 通过，页面错误 0 | 通过，页面错误 0 |
| Rust 格式检查、diff whitespace | 通过 | 通过 |
| 实际代理队列源码 + 生产编排抽取的定向 Rust 测试 | 8/8；队列与编排源码两分支相同 | 使用同一源码结果 |
| 完整 Cargo crate 检查 | 未执行：磁盘准入拒绝 | 未执行：同机相同限制 |

浏览器逐项结果见 [main](main-browser.json)、[forced](forced-browser.json)。截图 [main 串行](main-serial.png)、[main 并发](main-parallel.png)、[forced 串行](forced-serial.png)、[forced 并发](forced-parallel.png)。构建与前端测试尾部输出保存在同目录 summary 文件。

浏览器测试通过持有 NDJSON 最终结果的 gate，确认账号尚未完成时界面已显示进度；覆盖 200 个账号、十次依次发送的 20 账号批次、默认 `parallelByProxy: false`、手动开启 `true`、活跃账号数、参数记忆与重开弹窗回到串行。接口完全由模拟数据替代，不证明真实代理或数据库集成。

## 定向 Rust 验证

[rust-focused-tests.log](rust-focused-tests.log) 记录 8 项通过：串行原序、不同代理重叠且同代理互斥、共享代理锁、通用并发上限测试（测试参数为 3）、失败后继续、生产编排 Send 与活跃索引、实际锁注册表复用、请求默认串行和 URL 代理身份归一化。

四项队列测试直接包含 `src/admin/inventory_push_queue.rs`。其余测试通过 [orchestration-harness.rs.txt](orchestration-harness.rs.txt) 抽取未改写的生产编排方法、代理锁注册表、代理键函数和请求结构，使用无副作用存储／导入／代理类型替身。依赖来自本机已有兼容缓存，使用 Rust 1.92 直接编译，仅写本轮临时目录；不修改或清理共享依赖缓存。这个结果不是完整 crate 或真实上游测试。

[source-hashes.json](source-hashes.json) 保存 main 最终被测源码 SHA-256；forced manager 本身含分支特有代码，只同步新增代理解析方法；API 类型也仅补新字段。

## 完整构建限制

[cargo-admission.log](cargo-admission.log)：`bash feature/tests/run-cargo-scoped.sh inventory-proxy-push-final -- cargo check --locked` 退出 75，可用约 14.4 GiB，要求保留 20 GiB 加 12 GiB 构建预留。wrapper 已删除 scoped target 并释放 reservation，未降低阈值。

曾尝试只读复用本机缓存作全 crate metadata 检查，缓存含多套 serde/chrono 等依赖组合，产生版本不匹配错误，作废；未将其视为编译结果。对应大型错误输出和临时元数据已清理。

## 复现与清理

- 前端：`pnpm --dir ui build`；`node --experimental-strip-types --test ui/tests/*.test.ts`。
- 浏览器脚本 [browser-check.cjs](browser-check.cjs)，先在对应分支启动 UI production preview，再设置 `UI_CHECK_BASE`、`CHECK_BRANCH`、`PLAYWRIGHT_CORE` 运行；脚本输出到 `tmp/inventory-proxy-push`。所有 API 使用本地模拟。
- 定向编译 harness 使用同版本兼容依赖；将 `@QUEUE_SOURCE@` 替换为队列源码绝对路径后以 `rustc --edition=2024 --test` 编译，设置 tokio、futures、parking_lot、serde_json、serde、sha2、url 的 `--extern` 及依赖搜索路径。
- 本轮 UI preview 只使用 19047、19048，验证后关闭。测试浏览器均由 finally 关闭；测试二进制、长类型错误、临时 metadata 与原始截图按本轮归属清理。其他服务、claude-pool 的运行测试和共享构建缓存保留。
