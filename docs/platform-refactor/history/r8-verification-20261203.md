# R8 清壳与测试目录收尾验收

2026-12-03，基于R7 `bab232ef`，仅在`feat/platform-refactor`独立worktree实施；全部本地门禁通过，R8本地实施与验证完成。不推送、不发布、不碰main或现网；完整目标持续推进，goal工具的旧blocked状态无恢复接口，不作为实际执行阻塞。

旧`src/account/`、`src/anthropic/`、`src/model/`及token过渡壳均不存在；所有caller改真实领域路径，storage::redis_cache桥和两旧请求type alias移除，实际调度实体改名DispatchManager。有意公共契约重导出保留。真实模块依赖24→0，protocol字面量仍13，明确留R9处理，未放宽检查器。

| 门禁 | 真实结果 |
|---|---|
| 默认完整矩阵 | 1373 passed / 0 failed / 13 ignored，545.78s |
| 无默认完整矩阵 | 1373 passed / 0 failed / 13 ignored，614.11s |
| 独立原8项时序 | 8 passed / 0 failed，58.01s，真实PG/Redis14 |
| Clippy正式基线 | 551≤R0 598，159buckets，31.37s |
| UI | 179 passed / 0 failed，1.197s；Vite生产构建3.97s |
| fixed SSE / golden / support定向 | 3/0 5.07s；2/0 .29s（48golden fixture）；37/0 .05s |
| 格式 / diff / 旧路径 | cargo fmt及diff通过，旧桥/目录/类型alias/legacy函数/export机制无源码残留 |
| 源码冻结 | 252Rust（含外部migration测试）零漂移 |

全部Cargo串行、jobs1、Rust1.92、共享target；完整矩阵单线程、REQUIRE_STORAGE_TESTS=1，专用PG35432/Redis36379。R8为路径/类型及测试文件收尾，不重新运行已在R7完成的quick/defaults负载；没有新增运行时调度算法。

## 固定预期的独立来源

删除临时legacy_sse_chain前，保留原函数及两原断言，加入一次性的测试旁路输出机制；两次独立真实执行384组合均先通过legacy/current对比，再只从legacy写出expected。两份原字节同：7,934,200B，SHA256 `f27e250d69a5b5ef4719490ba1b2ba2dbab41aa741890f5a4cec7c27df18a287`。旧函数body相对R7原字节保持，来源记录见[两次导出验证](r8-evidence-20261203/sse-legacy-two-export-verification.json)。

新增fixture以gzip mtime0确定性压缩为134652B，解压与原导出逐字同；384唯一组合、1024逐事件capture、1216输出均结构核验。[manifest](r8-evidence-20261203/sse-fixed-fixture-manifest.json)。原4份snapshot及48golden完全不改，第一对比测试读取既有48case snapshot，第二读取新固定fixture，运行时各只执行current链。旧assert有序保留，并新增22条参数/逐事件字节/capture检查；不存在current自比。[独立退役审计](r8-evidence-20261203/sse-retirement-audit.json)。

精确退役范围仅旧函数、临时导出机制、CPU基准的legacy selector及其独占test-only mask wrapper；CPU保current fixture/seed/循环/计数，仍ignore，描述同步。零caller的旧normalize_catalog_model过渡wrapper一并删除。

## 测试与可见性

12旧model_support测试按9个中立support、3个Claude展开归属搬移，原item/属性/body字节保持。419dispatch测试物理拆到12leaf，共享helper依消费闭包留dispatch/tests/mod.rs；golden物理归shaping。跨层集成仍由dispatch::tests显式path挂载，保原private scope，未扩大production可见性或新增转发API；独立原生平台测试仍直接由平台拥有。该物理归属与逻辑集成hub的区别已写入03§13，不称完全解耦。

原include_str静态检查继续读取src/dispatch/mod.rs，仅将相对路径改为manifest路径，断言保持。完整1408旧tests保名，无缺失/新增；13ignore仍13。6682旧test断言全保→6704，独立全源码6810旧assert全保→6832；新增22均在2SSE测试。除2SSE来源替换、CPUselector退役外，规范化路径/类型/格式后的旧testbody全部一致。[不变量](r8-evidence-20261203/test-invariants.json)、[挂载与冻结](r8-evidence-20261203/mount-and-freeze-check.json)。

## 原失败保留

S1测试编译E0252：旧别名合并后gateway/entry重复DispatchRequest导入，移除重复后S2通过1m44s。S3split测试编译通过1m36s。首次正式Clippy非test发现合并导入误留cfg(test)，测试目标未暴露生产缺类型；恢复原生产可用导入后S5Clippy和双矩阵通过。两个原失败日志保留，不把仅test编译说成完整生产编译验收；没有修改测试timeout、known清单或旧expected。

本步完整结果日志SHA见[索引](r8-evidence-20261203/verification-log-hashes.json)，详细检查点见[实施记录](r8-implementation-checkpoints-20261203.md)。专用容器留供R9，没有本轮HTTP/load进程；共享target与其它服务保持。52旧golden/snapshot和两检查脚本保护资产均保持，新增gzip有独立来源而未覆盖旧资产。
