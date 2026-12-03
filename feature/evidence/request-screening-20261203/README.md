# 可编辑请求筛查与现网节选回放验证

日期：2026-12-03。仅main、forced-main本地工作树，未提交/发布/生产部署。承接思考文本输出隐藏，最终范围已扩展为可编辑规则系统；早期五项硬编码原型及其旧浏览器脚本不作为当前验收。

## 最终功能合同

- 独立“运行→请求筛查”标签页，16条可编辑模板（默认关闭），最多64条。每条支持off/observe/block，类别、范围、关键词组合AND/OR、正则、排除项、窗口/结构阈值、路由前缀和Key ID豁免。
- 范围默认system/current user，历史user/tool_result须显式选；不扫描工具定义或assistant历史。引用、代码、否定和讨论过滤可配。NSFW/酒馆/角色/指令覆盖/思考等模板分开，不把技术领域词整体当黑名单。
- 同Key重复行为是独立匹配类型，当前文本指纹按规则定义、Key、路由、模型隔离，最多4096指纹、1000个时间点；仅进程内，不作跨副本或训练用途推断。
- 原始入口在所有raw外部池分流前筛查；OpenAI适配后进入同一入口。Observe限频写日志带ingress_id，block记录 `request_screening_blocked` 与规则身份，不保存正文、不自动封号。
- 规则保存校验ID、总数、总字节、词数、枚举、结构阈值和正则复杂度；编译缓存4版本。请求内文本解析与规范化复用，不每条重复解码原始请求。
- 逐行词表/组合/排除项粘贴，JSON导入先校验、确认新增/替换再进入草稿；导出当前全部规则。试测使用实际Rust检测器，不发上游、不保存正文、不修改重复计数。

## 验证路径

Rust1.92.0、scoped wrapper目标/磁盘reservation，debug info关闭，3编译job。筛查策略/热路径/预览/上下文/行为隔离/配置与审计测试；90路由×协议×stream×action组合；旧reasoning_guard与入口拒绝回归；实际9,678节选审计；开发二进制构建。

前端TypeScript+Vite与109项Node测试，Chrome+模拟API通过独立标签页、16模板、新增修改、组合词/排除项、刷新、实际草稿传输、逐行粘贴、JSON校验确认与同ID替换、新ID添加、删除、导出、模板复制和390px布局。[最终浏览器复现](browser-editable.cjs)。浏览器API模拟只验证交互/传输，实际匹配由Rust用例与节选回放验证。

最终两分支各21项定向Rust测试通过（筛查9、思考索取5、强制隐藏5、拒绝计数2）；main额外节选审计1项通过。两分支fmt、开发构建、UI109测试与TypeScript/Vite通过；浏览器各12项检查通过。首次fmt发现import换行，修正后同批次重跑成功。前端使用本机Node/pnpm，未认证固定release工具链。

- [最终计数、命令、环境与二进制SHA](validation-summary.json)
- [冻结源码：两分支各30个文件](source-hashes.json)
- [main Rust摘要](main-rust-summary.log)、[forced Rust摘要](forced-rust-summary.log)
- [main浏览器](main-browser-editable.json)、[forced浏览器](forced-browser-editable.json)
- [main构建资源盘点](main-build-inventory.json)、[forced构建资源盘点](forced-build-inventory.json)

实际9,678节选回放中182个不同节选命中特征，固定短题22个全部覆盖；两条工具说明与安全文档讨论放行。分类去重与证据局限见[分析报告](../../../docs/analysis/k1-request-screening-analysis-20261203.md#最终节选回放结果2026-12-03)。

## 运行边界

未连接生产或重放真实上游；未替换另一checkout持有的19023。真实Claude CLI、完整Rust/TLS、release、Docker发布不计为本轮通过。临时预览19055/19056已关闭，两个本轮tmp目录及候选二进制已删除；scoped target与reservation已自动清理。资源盘点两分支均target=0、reservation=0、target_process=0、blocker=0；其它任务资源及19023 PID19654保留。

规则推导、源文件校验、样本局限、537条参考词处理与跨服务重试边界见[分析报告](../../../docs/analysis/k1-request-screening-analysis-20261203.md)。
