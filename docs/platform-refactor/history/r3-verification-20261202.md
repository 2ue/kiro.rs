# R3验收证据（2026-12-02）

分支 `feat/platform-refactor`，独立worktree，基于R2 `9474a323`。源码已集成且最终门禁通过；不推送、不发布、不修改main/现网。

| 门禁 | 最终结果 |
|---|---|
| 默认完整矩阵 | 1266 passed / 0 failed / 12 ignored，640.99s |
| 无默认完整矩阵 | 1266 passed / 0 failed / 12 ignored，697.81s |
| 时序完整集合 | 8 passed / 0 failed，57.38s；负载约11 |
| Clippy1.92 | 597 warnings / 135 buckets，≤R0上限598；无新增allow |
| UI | 179/179测试通过，Vite构建4.44s |
| golden/重构快照/迁移 | 两矩阵通过，预期文件未改；首批定向181/0/1 ignored |
| fmt/diff/文档链接 | 最终通过 |
| 模块/协议报告 | 48条过渡依赖/10条字面量；shaping内部0违规，R9全仓清零 |

最终源码哈希在验证前后完全一致。固定Cargo与RUSTC1.92.0，共享target，jobs=1和单测试线程，各Cargo批次串行。无默认测试编译同时证明无默认构建。完整日志与源码/二进制/日志SHA256见 `/tmp/platform-refactor-r3-verification.json`。

实现：公共usage/TTL/块/能力纯值、shaping算法与tracker、纯投影/成本/模板/零用量、Claude输入/会话/JSON协议方法、O2/O7/O8均落实。模板按策略按需提取块与首轮标记，随机调用次数和提交顺序保持。路由策略按配置代际预编译流/非流两份Arc，18参数与旧构造一致，生产无DerefMut；测试只改构造与06明确允许的O2/O7断言。

机械对照：cache原204函数（87测试）、bounded/plus/control原30/27/45函数（7/9/18测试）、成本等25项函数、Context方法、会话6函数保持主体；签名变化的tracker/投影/模板逐项核对原顺序。原72项R2测试、golden、快照未改预期。

历史失败：时序前三轮依次7/1（快慢池）、7/1（恢复流量）、6/2（恢复流量和PG writer，外部负载55）；快慢单项复测1/1。未改源码或断言、未加豁免；低负载同冻结默认二进制完整8项最终通过。失败原因的可证据范围见 [时序审核](r3-timing-audit-20261202.md)，不能把负载或随机性直接写成已证实根因。中间默认1266/0（503.64s）未替代最终源码的完整绿矩阵。

清理：本轮PG测试schema最终剩0，专用Redis FLUSHALL成功。容器留后续复用，所有目标完成后删除；共享target和其它项目数据保留。

本地日志：`/tmp/platform-refactor-r3-{default-final,no-default-final,timing-low-load,clippy-final,ui-tests,ui-build,fmt-check-final}.log`。早期时序日志另保留。下一步R4响应侧适配器与SSE单次解析，预研 `/tmp/platform-refactor-r4-readonly-notes.md`。
