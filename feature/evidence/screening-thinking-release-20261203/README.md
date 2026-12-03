# 请求筛查路由与思考策略发布验证

2026-12-03。本目录记录 main `v0.0.278` 与 forced `forced-v0.0.289` 的实际发布质量和镜像证据。两分支发布工作流、GHCR 双架构、latest 指向及无网版本检查均已完成。

## 功能范围

- 筛查新增 `external_only`：命中只允许配置的外部池，无可用池拒绝；外池失败不得本地救援，发送预算禁止本地账号与 MCP 发送。
- 统一筛查审计记录涵盖普通筛查、旧 `reasoningExtractionGuard` 和筛查内部失败；拒绝事件不受一般拒绝采样影响。记录规则身份、关键词、有界且脱敏上下文和失败原因，不保存完整请求。
- 独立请求筛查记录页提供服务端分页、过滤、全范围计数与失败原因；用量页含命中标识。
- 思考计算与可见输出分别支持双三态；按路由、模型配置，缺省 `thinkingPolicy.rules=[]` 跟随用户。forced 保留专有映射，通用策略按原始外显模型生效。

## 版本与源代码

| 分支 | 功能落点 | 发布提交 | 版本基线 | 本轮 tag |
| --- | --- | --- | --- | --- |
| main | `8feac703`、`92634f01`、`619d5228`、`6fa7cff2` | `e5f718f6c29c6f21f677bf2b65b81491d6df1eee` | `v0.0.277`（有成功镜像） | `v0.0.278` |
| forced-main | 合并至 `cb82611b204de7bc3d88342fe98592e04ae6471f` | `7da6076fad479eb43b6f73519be4e1ba3ae3b82d` | `forced-v0.0.288`（有成功镜像） | `forced-v0.0.289` |

发布使用 rust-crate 模式，仅更新 Cargo.toml 与 Cargo.lock 根包版本；没有修改依赖。main 版本元数据由 `f4f600e5` 和 `e5f718f6` 两个独立 release 提交组成。分支先推送，远端 SHA/标签/根包版本复核后再推 annotated tag，无 force push。

## 完整质量结果

| 检查 | main 278 | forced 289 |
| --- | --- | --- |
| default Rust | 3290 通过、0 失败、19 忽略 | 3457 通过、0 失败、19 忽略 |
| no-default Rust | 3290 通过、0 失败、19 忽略 | 3457 通过、0 失败、19 忽略 |
| kiro_loadtest | 两种 TLS 均 31 通过 | 两种 TLS 均 31 通过 |
| 时序组 | 10 通过 | 10 通过 |
| Clippy | 744 ≤ 849 | 738 ≤ 849 |
| UI 构建、格式、release 构建 | 成功 | 成功 |
| 完整任务 | [47066227419](https://github.com/2ue/kiro.rs/actions/runs/47066227419)，success | [47066474666](https://github.com/2ue/kiro.rs/actions/runs/47066474666)，success |

两种 TLS 均实际启用 PostgreSQL/Redis 检查；新筛查记录持久化、过滤、分页、全范围计数，以及旧 guard 合并、不采样、external-only 端到端和本地/MCP 发送禁止均通过。精简任务输出见 [quality-summary.json](quality-summary.json)，任务结构见 [main-quality.json](main-quality.json)、[forced-quality.json](forced-quality.json)。忽略的测试不计为通过。

之前两次代码状态的 Linux 完整门在既有 stream-precommit 外部回退用例发生 debug 栈溢出，后续 push 将任务取消；它们不计为成功。`619d5228` 将共享 continuation future 置于堆上，最终上述两个发布提交的该五轮用例均通过。没有增大测试线程栈或删除断言。

已有本地交互证据：main 前端109、forced前端112；两分支各14项 mock API 浏览器检查，最后 guard 补丁 UI 类型检查通过，见 [实现证据](../screening-thinking-routing-20261203/README.md)。这些检查不冒充真实上游实测。17机器 f1–f5 的10次调用对应旧288现网配置，不作为278/289新功能实测；本轮未重新操作生产、19023实例或其他会话的工作文件。

## 发布状态

- forced 发布：[47068328187](https://github.com/2ue/kiro.rs/actions/runs/47068328187)。
- main 发布：[47068374641](https://github.com/2ue/kiro.rs/actions/runs/47068374641)。
- 两个发布工作流均 `success`；main 发布附加 PostgreSQL smoke **1通过**，forced 发布内置 full gate 再次两种 TLS 各3457通过、0失败、19忽略，loadtest各31、时序10通过。
- main 镜像：`ghcr.io/2ue/kiro-rs:0.0.278`，index `sha256:e10861e532d7509534a4b34a39101a4ef7a42d235eab9c0835c65c63299a50af`。
- forced 镜像：`ghcr.io/2ue/kiro-rs-forced:0.0.289`，index `sha256:0ef08e4bda7c8420cd3641bddaac90d5b2c53944743223f571b6127b57985359`。
- 两镜像均有 `linux/amd64`、`linux/arm64`；固定版本与 `latest` digest 一致，两平台 OCI version/revision 与发布版本、代码 SHA 对应。无网、只读 arm64 容器分别返回 `kiro-rs 0.0.278` 与 `kiro-rs 0.0.289`。
- 详情：[main镜像](main-image.json)、[forced镜像](forced-image.json)、[main发布](main-publish.json)、[forced发布](forced-publish.json)、[发布附加质量](publish-quality-summary.json)。
- [构建资源检查](build-inventory.json)：0 target、0 reservation、0 blocker，release gate pass；[临时文件清理](cleanup-summary.json)记录本轮 forced 临时日志6文件、57580字节已清，原symlink和其他会话文件保留。
