# 思考策略默认值与强制覆盖验证

本轮把计算、展示、预算的缺省行为与强制策略收敛到 `thinkingPolicy`。合法客户端参数优先；每个默认维度可选 `preserve`，不补值、不修正。全局和规则级强制计算、强制展示分别控制；旧 `forceHideThinking` 仍为最高优先隐藏。

配置和优先级见[目标合同](../plantree/plans/rust-runtime-scheduler-stabilization/topics/thinking-defaults-and-overrides.md)。计算意图在入口解析后保存，模型映射、提示词注入和外部 normalized 转发重用该意图；`force_off` 不会因后续映射、effort 或后缀重新开启。

## 已完成验证

main：策略测试 16 项、展示测试 11 项、入口 19 项、类型 11 项、normalized 外部转发 5 项均通过，`cargo check --no-default-features --all-targets` 通过。两分支 TypeScript 检查和 Vite 生产构建通过。Rust 使用单 job、关闭 debug/incremental、独立 target，main 批次 target 约 1.49 GiB，结束后已清理。

指定本地实例 `127.0.0.1:19023` 使用本轮冻结候选二进制，SHA-256：`1931e897fe3e59373159908f68ae94deb183cf58a72000dd44b1db05c13010bc`。测试通过 Admin API 临时创建本地受控 Anthropic 上游，结束删除该池并核实 runtime 配置恢复。未导入真实账号，未修改 17 机器配置。

| 验证 | 实际结果 |
| --- | --- |
| C1：adaptive + updates | 出站保留 updates |
| C1：adaptive + summarized | 出站保留 summarized |
| C1：preserve 且无 thinking | 出站仍没有 thinking |
| C2：Claude Code 2.1.280，force_on + force_show | 出站 adaptive + summarized，effort=high；真实 CLI 收到 thinking_delta，最终结果 pong，output_tokens=12，thinking_tokens=6 |

C2 使用真实 Claude Code CLI 和受控上游，证明代理协议与 CLI 解析连通；思考文本为测试夹具，不作为真实模型推理质量证据。指定测试数据库没有真实账号，本轮未进行真实上游账号调用。浏览器自动化两个入口均连接超时，未声称通过浏览器操作验证；前端已完成类型检查与构建。

## 发布前发现并修复的边界

- 后续塑形删除 `output_config` 后，恢复入口意图仍需恢复合法客户端 effort；避免显示/映射阶段丢失合法参数。
- forced 的目标能力校验直接接收请求模型名称，避免只为替换 model 而克隆完整多模态请求。
- 显式自定义预算不能被旧预算兼容器提前填入的值覆盖：`max_tokens=4096`、`thinking.type=enabled` 且缺预算、配置默认 2048，旧顺序实际出站 3072。新顺序将自定义预算交统一默认解析，未配置自定义预算时保留旧兼容路径。HTTP 回归检查 usage 中的入口最终预算，并覆盖缺失和低于最小值两种情况。
- forced 旧发布 0.0.292 的唯一失败是持久化 worker 每五秒 flush 与测试五秒截止竞态。最新远端 0.0.293 已采用主动 drain 后检查 durable state，并发布成功；本轮合入该修复。

正式镜像发布以远端质量门、双架构镜像和 manifest 全部成功为准。版本与实际运行不混淆：本轮发布不自动升级 17 机器服务。

forced 最终定向验证已通过：展示 11、入口 21、类型 11、normalized 外部 5；全目标 no-default check 通过。策略初次 19 项通过，预算矩阵扩展后还将单独复核。验证期间没有并行启动第二条本任务 Rust 构建。
