# 成本优先图片路由验证与发布交接

候选：`feat/forced-model-fallback-vision-20261205`，基线 forced-main `8278a552`。生产 f1 只读，没有部署或修改配置。

已完成：

- f1 按索引有界采样、目录与两类明确错误原文，见 [分析](../../../docs/analysis/forced-account-fallback-vision-20261205.md)。脱敏归档留在本树 tmp/prod-evidence/20261205-f1-model-vision。
- 图片路由默认关闭，配置目标默认 Haiku4.5，可仅不支持图片时切换；当前、历史及工具结果的图片参与判断。
- 视觉模型在强制映射、窗口/思考/缓存/转换之前决定；外显模型保留，usage 的 upstreamModel 与 modelResolutionNote 用于审计。
- UI `npm --prefix ui run check`、生产 Vite 构建与 scoped fmt 已通过。
- `node feature/tests/forced-model-list-config.test.mjs` 通过；修正旧 fixture 的 ES2022 模块配置以支持现有 JSON import attributes。
- HTTP matrix 已写入，覆盖 stream/nonstream × text/current/history/tool_result/disabled/supported/always/invalid_target，验证图片保留、单次出站、SSE结束、actual upstreamModel与外显model。

待完成，不能记为通过：

- 后续修正的最终 scoped fmt、Rust图片定向/forced回归/all-target check。
- 真实 CLI 读取图片后的工具结果请求路由（C2/C4）。现有受控上游测试可复用指定19023实例；不能把仅HTTP mock记为真实CLI。
- 新图片入口的混合流式突发/错误恢复与资源检查（无需生产负载）。
- 合入最新 forced-main 思考策略，解决冲突后定向复核；独立发布并核验CI、双架构manifest/digest。

构建与发布约束：本地只跑一条Rust编译，单任务、6GiB构建预算、磁盘保留20GiB；按分支批次清理自身target。发布由子代理处理；遇CI失败修复重发。不要提交 ui/node_modules 符号链接、生产raw或临时产物。按账号兜底另有优先级决策，当前图片提交不实现或暗中改变账号调度顺序。

补充修正：视觉目标能力校验移到本地模型解析之后，外部 direct policy 先完成；新增流式/非流式回归证明无效本地视觉目标不阻断外部池，外部池保留原始模型和图片。检测时机文档改为“规范化入站请求”，不声称裁剪后二次路由。
