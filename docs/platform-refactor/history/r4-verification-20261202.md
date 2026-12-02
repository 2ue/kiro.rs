# R4 验收证据

2026-12-02，独立 worktree `2ue_kiro.rs-platform-refactor`，分支 `feat/platform-refactor`，基于 R3 `68602649`。本地门禁完成；未推送、未发布、未修改 main 或现网。当前步骤与后续安排见 [PROGRESS](../PROGRESS.md)。

响应侧协议已通过静态注册的 Claude 适配器接入，覆盖流语义、usage codec、原始 usage patch、模型回写、错误分类与渲染、early commit 及诊断。SSE 编排进入 dispatch，逐行 Value 在处理链与最终 yield 摘要间复用；history 保留多输出、thinking 原子缓冲、字节上限及兼容慢路。account 中的调用、捕获、IO 与调度壳按迁移表留至 R5。

| 门禁 | 最终真实结果 |
|---|---|
| 默认完整矩阵 | 1348 passed / 0 failed / 13 ignored，1314.43s |
| 无默认完整矩阵 | 1348 passed / 0 failed / 13 ignored，1184.50s |
| 时序完整集合 | 8 passed / 0 failed，70.57s |
| Clippy，Rust 1.92.0 | 586 ≤ R0 598，136 buckets；34.14s，基线按迁移后的路径更新 |
| 前端 | 179 passed / 0 failed，构建23.90s；UI源码未改 |
| 格式 / diff / 文档 | fmt、diff check通过；159个本地链接无失效 |
| O6 quick | 16 scheduler + 5 overload 全部PASS，exit0；严格检查21报告/阶段，独立cleanup0 |
| 资源补证 | 相同冻结binary，完整queue_overflow另跑1/1 PASS；客户端退出后0/10/30/100秒资源判定PASS、cleanup0 |

两个完整矩阵使用真实专用 PG / Redis，强制存储测试、单测试线程；包含48 golden、配置/路由/整形/SSE快照与迁移冒烟。共享target、jobs=1，Cargo与负载串行。普通服务只必要构建一次，debug候选SHA256 `b09e93c5b6ca3bf7f1b84585b89c4a205e924499abad6c3d331e9b4f74968f81`；quick及补证均使用该复制冻结文件，无自动构建。

独立SSE oracle创建于O6改写前，SHA256始终为 `faab3cad3120968d0a57577e25c573b349fcfb38603efe1d45df570f1d4e6114`，未更新期望。旧517个含断言函数/2758个断言宏保持；其后唯一新增测试准备为nonstream预算前预热，移除该10行后原R3测试前缀与目标函数逐字节相同。storage三处hard cutoff改取PG时钟属于构造调整，旧assert/超时与生产SQL均不变。新增响应上层反依、dispatch具体adapter依赖和生产协议字面量均为0；全仓报告49/10仍属R5–R9过渡项。

CPU短测同16896事件、相同输入hash、2305024输出字节与38912估算token，user+sys从1.02s到0.73s（约28.4%）。这是debug单次处理链测量，不含最终yield guard，不代表端到端改善。quick的CPU/资源完整字段保存在[脱敏报告](r4-evidence-20261202/quick-evidence.json)。quick没有采集TTFB、total p99、首thinking/text延迟或请求编号样本，未宣称覆盖这些指标。

quick异构场景RSS36.9/69.3/27.5MiB、FD82/107/66，other24保持。overload原采样未传端口、且在client Agent关闭前，所有TCP误归db，不能将末FD384等解释成DB连接泄露。补证按原queue完整profile，精确端口分类：退出后下游回监听器1、other24；usage backlog1207→503→0（30s），100s时RSS31.2MiB、FD57（上游19、PG9、Redis4）。在现有池上限及恢复口径内通过；该单burst/100s观察不替代长soak。

本轮失败、中断与修正均保留在[实施检查点](r4-implementation-checkpoints-20261202.md)：无默认两轮分别5项/1项失败；同binary定点通过；第三轮再次nonstream失败后停止，日志无完整结果，不计通过。原nonstream300ms预算含冷准入，与“已发出响应等待”测试目标不同，按I2只在budget前加载真实PG/Redis依赖；原300ms/1200ms/8s/10s及assert不变。最终双矩阵重新完整通过。时序首轮7/1（恢复池末轮0/256），完整复测8/0；未修改断言或豁免，也未将负载/随机性视为已证实根因。

资源补证还发现两个工具问题：临时采样器漏计lsof短行，已从保留原始lsof重算18样本、保留原JSON与hash；运行脚本在采样结束后解析错误，trap仍返回0，因此不采用该exit0作为补证通过依据。全部原始采样已完成，随后独立对报告副本执行overload判定、资源判定和清理复查，三者均通过，无需重跑负载。没有改仓库runner或原quick结果。

本轮服务/mock/新负载DB/Redis13已清理，矩阵DB保留；遗留专属测试schema及Redis0在验证停止后清理。专用PG/Redis容器保留后续步骤复用。只归档脱敏摘要与哈希，不提交凭据或完整原始日志。

证据入口：[固定源码/日志哈希](r4-evidence-20261202/verification-hashes.json)、[quick](r4-evidence-20261202/quick-evidence.json)、[资源补证](r4-evidence-20261202/resource-settle.json)、[CPU短测](r4-evidence-20261202/cpu-result.json)。完整本地运行索引 `/tmp/platform-refactor-r4-verification.json`；原始日志路径及所有中间事实见实施检查点。下一步R5请求侧适配器与gateway/dispatch拆分，接口候选 `/tmp/platform-refactor-r5-contract-candidate/README.md`。
