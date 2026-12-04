# 独立价格目录修复验证

日期：2026-12-04 Asia/Shanghai。

源码基线：main `7f0fc0d4b4acc3cf35942464205c5cfa5906b8cf` 加本次未提交工作区改动。

实现与范围见[计价主题](../../../docs/plantree/plans/rust-runtime-scheduler-stabilization/topics/account-independent-pricing.md)。本轮没有发布、部署或写入生产，也没有重算历史 usage。

## 验证

| 检查 | 命令或场景 | 结果 |
| --- | --- | --- |
| Rust 价格目录 | `cargo test --locked anthropic::pricing::tests -- --nocapture` | 15 passed / 0 failed |
| 外部池费用回归 | `cargo test --locked external_pool::tests::external_pool_billing -- --nocapture` | 4 passed / 0 failed |
| 全目标编译 | `cargo check --locked --all-targets` | exit 0 |
| 格式 | `cargo fmt --check` | exit 0 |
| UI | `pnpm --dir ui run build` | 类型检查与生产构建 exit 0；保留既有大 chunk 提示 |
| 浏览器 | 独立临时 mock：能力目录为空，价格目录含 250 个外部型号 | 无账号能力时展示价格；默认 100 行；加载至 200 行；搜索精确型号仅 1 行；无匹配显示空状态，均通过 |
| 差异 | `git diff --check` | exit 0 |

Rust 命令均经 `feature/tests/run-cargo-scoped.sh` 执行。构建批次 `independent-pricing` 结束回收 target（约 3 GiB），输出 `removed=true reservation_released=true`；格式批次也已回收。

清理后只读构建产物盘点：`targetCount=0 reservationCount=0 targetProcessCount=0 blockerCount=0`，进程检查完整。

浏览器 mock 只监听 `127.0.0.1:19094`，未启动 kiro 服务或访问生产。测试后关闭测试页并停止 mock；该端口没有遗留监听。原有 9023 项目开发服务未停止。

Rust 覆盖：无账号输入的新 Claude/外部文本模型计价、thinking/日期别名、未知模型未定价、供应商精确匹配与未知供应商不借价、非 Claude 缓存费率、无效/非文本条目排除、手工覆盖保留和持久化快照恢复、失败或空源保留最后成功目录、原有 1 小时缓存费用。

环境：本地 Node `v24.21.0`、pnpm `10.34.6`、login shell 默认 Homebrew `rustc 1.98.0`；构建继承本地 PATH，未显式钉住 CI 的工具版本。不是发布环境一致性验证。

未跑完整 Rust 套件、release 二进制构建、真实 PostgreSQL 持久化集成、真实 Claude CLI 或现网请求。此次不改变请求/响应协议；不将这些未运行检查计为通过。

## 最终文件 SHA-256

- `src/anthropic/pricing.rs`: `7cb9afcb68b36513ab93ff0176c1c0fc6ac3eeae7c3493a219273a4082613902`
- `src/admin/service.rs`: `e60eeb17aeab9ff2579c568e53bf5f7331a2fdcc13c03d0f671dec7c38714447`
- `src/main.rs`: `3da78a22f748c77b3702aa49e0a57432d8922c8f8e1417658fa85641f0e219b6`
- `ui/src/features/models/models-page.tsx`: `ff6be52970e1b4f548088f168aa2f49bd3c98e44aab38aa2ee739c8192fa7aa9`
