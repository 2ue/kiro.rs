# R5 验收证据

2026-12-03，独立 worktree `2ue_kiro.rs-platform-refactor`，分支 `feat/platform-refactor`，基于 R4 `19a7770d`。本地门禁完成；未推送、未发布、未修改 main 或现网。状态以 [PROGRESS](../PROGRESS.md) 为准。

请求侧适配器已接入鉴权、探测、缓存、路由功能、本地端点、上游准备及账号探测。gateway负责入口与上下文构造，dispatch拥有调度请求、服务组合和预算单源；account实现按职责迁入dispatch，anthropic目录已删除。协议解析缓存仅由所属适配器读取，流/错误/发送/捕获复用同请求adapter。

usage保留写入/查询/额度/关闭编排，通过自身四组端口访问storage的31个既有方法；app/gateway注入实际实现及同步采集observer，质量纯值由accounts拥有。原SQL/Lua、key/TTL/timeout/重试、原断言均保持。旧typed payload runtime已退出生产调用，独占闭包仅参与测试，原算法与测试保留；五个真实raw生产入口和共享函数仍生产编译。

| 门禁 | 当前真实结果 |
|---|---|
| 默认完整矩阵 | 1356 passed / 0 failed / 13 ignored，715.67s |
| 无默认完整矩阵 | 1356 passed / 0 failed / 13 ignored，810.13s |
| 时序完整集合 | 8 passed / 0 failed，67.84s |
| Clippy，Rust 1.92.0 | 553 ≤ R0 598，158 buckets，56.13s |
| 前端 | 179 passed / 0 failed，Vite生产构建58.95s，UI源码未改 |
| 格式 / diff / 文档 | cargo fmt、diff check通过；174本地链接0失效 |

最终源码冻结244文件，`/tmp/platform-refactor-r5-s8-source-hashes.json`；测试二进制编译2m34s成功。默认矩阵直接复用该binary，无默认经权威脚本串行编译和运行；真实专用PG35432/Redis36379、强制存储、单测试线程。共享target/jobs1/Rust1.92，全部Cargo串行。13个ignored与R4一致，8项时序集合已单独通过，其余ignored未冒称运行。

静态审计保留1386旧测试，新增7cache+1observer测试；S8增量205旧测试、1000断言宏、603函数体token保持。48golden+4快照+2检查脚本54资产原字节一致。入口字节透传、路由/配置/整形快照及迁移冒烟在完整矩阵中运行。SSE独立oracle仍保R0原文，R8才清理。依赖报告24项仅旧account/model桥，协议字面量报告13项分类记录；两检查器仍报告模式，不能宣称R9零违规门禁通过。

失败记录：S6首轮默认1354/1/13，usage池隔离round0整事务超原1秒。只读堆页/aborted事务已证实先取得独立usage连接并写明细、多组rollup后取消；精确延迟来源未证实，不认定checkpoint或flaky。定点1/0只作复现信息；后复跑因发现真实依赖环中断exit130，419已过但无完整结果，不计通过。随后S7端口倒置编译通过，Clippy692>598失败；按实际诊断清理导入、类型及测试闭包后S8为553。全部日志与修正见[实施检查点](r5-implementation-checkpoints-20261202.md)。

小型脱敏证据见[r5-evidence-20261203](r5-evidence-20261203/checkpoint-hashes.json)，完整本地运行索引`/tmp/platform-refactor-r5-verification.json`。PG只读抽样用于等待事件关联，不代表逐SQL延迟证明；没有为通过测试修改原assert/timeout或PG参数。

R5全部本地门禁已完成；下一步R6数据层增加平台维度，严格继续既定顺序。第一期真实发布、Gemini真实账号与最终发布门禁仍未发生，不以本地通过代替。
