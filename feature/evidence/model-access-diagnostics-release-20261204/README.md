# 同账号模型目录诊断发布证据

归档日期：2026-12-04。功能实现和本地结果见[实现证据](../model-access-diagnostics-20261203/README.md)。本目录以 GitHub Actions、GHCR 实物和版本冒烟为依据记录发布结果。

## 发布合同与源码

同账号手动目录诊断使用固定账号身份对照 IDE `AI_EDITOR` 与 CLI `KIRO_CLI`，完整分页后才给出当前模型结果；错误保留 last good 并显示本次未知。报告持久化、来源和账号隔离、跨实例冷却及双槽位准入，不发送推理，不改变账号配置或生产路由。诊断不能恢复上游撤销的权限。

| 分支 | 工作提交 | 独立版本提交 | 发布版本 |
| --- | --- | --- | --- |
| main | `e28536e5`；测试/质量修正 `80e67b11`、`34db03f3`；分布式HTTP证据 `2bf4eeea`、证据文字修订 `781d158b` / `a2d95b94` | `7ed4048e8bccd3d197e4b8eb3e8f9a9f2cb3d393` | `v0.0.279` |
| forced-main | 功能合并 `86b7ce2b`、修正合并 `359cb5f2`、`aa63506f`，HTTP验证合并 `71e8fb75` | `a0ea2e825d520715bfe7aee1840553b3eed74329` | `forced-v0.0.290` |

rust-crate 发布只更新 Cargo.toml / Cargo.lock 的 kiro-rs 根包版本，无依赖变更。版本基线为成功实物 `v0.0.278` / `forced-v0.0.289`；创建 tag 前重新 fetch 并核对远端SHA、标签与根包版本。分支先推、annotated tag 后推，forced tag 优先，无 force push。

## 完整质量

| 检查 | main 279 | forced 290 |
| --- | --- | --- |
| exact release commit 完整门 | [47148151202](https://github.com/2ue/kiro.rs/actions/runs/47148151202)，success | [47149544996](https://github.com/2ue/kiro.rs/actions/runs/47149544996)，success |
| Rust default | 3293通过、0失败、19忽略 | 3460通过、0失败、19忽略 |
| Rust no-default | 3293通过、0失败、19忽略 | 3460通过、0失败、19忽略 |
| loadtest | 两TLS各31通过 | 两TLS各31通过 |
| timing | 10通过 | 10通过 |
| Clippy | 744 ≤ 849，所有bucket符合原基线 | 738 ≤ 849，所有bucket符合原基线 |
| UI、fmt、release构建 | 通过 | 通过 |

两种TLS均执行真实PostgreSQL/Redis检查。目录诊断同身份、来源/分页/last-good与错误分类，持久报告账号/类型隔离、原汇总压缩迁移测试、流式heartbeat测试均通过。精简日志见[quality-summary.json](quality-summary.json)，任务结构见[main-quality.json](main-quality.json)、[forced-quality.json](forced-quality.json)。忽略项目不计通过。

前一功能SHA门亦通过：[main 47090505705](https://github.com/2ue/kiro.rs/actions/runs/47090505705)、[forced 47118817564](https://github.com/2ue/kiro.rs/actions/runs/47118817564)，见[feature-quality-summary.json](feature-quality-summary.json)。曾出现的Clippy多余借用已源级修正，未上调基线；本地全量3292通过/1失败/19忽略未写成整轮通过，迁移测试隔离复核及最终Linux全量以实际结果记录。

本地既有UI109、浏览器8项和双实例HTTP11项通过；HTTP证明跨实例全局双槽位返回200/200/409、冷却拒绝不发送、客户端断开仍保存并释放、账号配置未变和零推理调用，见[HTTP结果](../model-access-diagnostics-20261203/http-result.json)。这是本地假上游检查，未作为真实上游账号实测。本轮未操作生产或另一checkout的19023。

## 镜像发布

- 两个发布工作流均 `success`；main：[47156553935](https://github.com/2ue/kiro.rs/actions/runs/47156553935)，forced：[47155760034](https://github.com/2ue/kiro.rs/actions/runs/47155760034)。
- main镜像 `ghcr.io/2ue/kiro-rs:0.0.279` index：`sha256:dab8a7da64d3f2df33caa76371cf8b08e0b3beb3b6bd8f2be2616a2a8b8b1bf1`；forced镜像 `ghcr.io/2ue/kiro-rs-forced:0.0.290` index：`sha256:73eb426bd52568bf1e88b34c176fe54fd8640b4673b7042557917f63ebd7ec8f`。
- 两镜像均有 linux/amd64 与 linux/arm64；固定版与latest digest一致，双平台OCI version/revision与tag及发布SHA吻合。只读、无网arm64容器分别返回 `kiro-rs 0.0.279`、`kiro-rs 0.0.290`。完整平台digest见 [main-image.json](main-image.json) 与 [forced-image.json](forced-image.json)，工作流见 [main-publish.json](main-publish.json) 与 [forced-publish.json](forced-publish.json)。
- 前序真实失败及隔离复核见[功能证据](../model-access-diagnostics-20261203/README.md)。[构建资源门](build-inventory.json)结果为0 target、0 reservation、0 blocker；HTTP owned services/database已停删，随机Redis prefix剩余键0，见[清理记录](cleanup-summary.json)。
