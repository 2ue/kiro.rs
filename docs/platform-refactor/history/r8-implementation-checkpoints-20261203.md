# R8 实施检查点

2026-12-03，基于R7 `bab232ef`，独立worktree/feat分支；R7全门禁与quick/defaults/资源补证通过后才进入本步。Goal旧blocked无恢复接口，完整目标实际持续执行，不推送不发布、不碰main或现网。

范围：05 R8、04文件迁移、03§13最终测试归属。清旧account/model/token/redis_cache桥，真实AccountManager改名DispatchManager；保有意公共契约重导出。旧model_support12test搬归属，断言保持。大型dispatch/tests按被测模块拆分，shared helper保持test-only；golden归shaping、48资产不改。R0临时legacy_sse_chain退役前先用原函数生成独立固定诊断expected，保原逐事件字节/capture断言，不将两端换current自比。

已冻结R7默认/无默认test binary到/tmp/platform-refactor-r8-baseline，旧函数/资产hash为生成来源证据；先准备test-only输出固定预期，再全仓机械路径/类型改名和测试迁移，主统一Cargo，子代理只准备/tmp候选。


全仓路径/实体迁移51文件，旧桥5文件删除（含account/model目录、token），12旧model测试迁往support9/Claude3且完整item与tokenhash保持。模块依赖报告24→0，protocol字面量仍13留R9。S1编译仅gateway/entry.rs原同类型别名合并后DispatchRequest重复use E0252，删除重复导入；日志/tmp/platform-refactor-r8-s1-compile.log保留。SSE导出仍用原legacy函数并保持原两assert，尚未生成fixture。


S2路径迁移+旧oracle导出test编译通过1m44s；原legacy函数SHA/body与R7对照保持。两次真实export原legacy/current断言通过，384组合/1024逐事件capture/1216输出，raw7,934,200B SHA f27e250d69a5b5ef4719490ba1b2ba2dbab41aa741890f5a4cec7c27df18a287，导出逐字同。新增固定fixture gzip134652B，解压与raw原字节同。两旧测试保名字/原断言，legacy来源改已固定预期，并增加逐事件字节检查；旧4快照不改。旧SSE函数与导出机制删除，手动CPU基准仅保current，不自比。

最终测试目录落位决策：跨层集成测试物理随能力归shaping/platform目录，但仍由dispatch::tests通过显式path挂载，共享原private scope及test-only fixture；golden物理归shaping而由dispatch挂载。避免为搬测试扩大生产pub(super)边界、增大量转发wrapper或重复整套fixture。独立原生平台测试仍由平台模块直接拥有。03§13将明确物理归属与逻辑集成挂载差别，不伪称所有测试逻辑完全解耦。


419测试按最终12leaf物理落位，141helper依赖闭包：单owner内聚、跨owner共享留1046行dispatch/tests/mod.rs。原test item逐字同；golden全文件原字节移shaping，由dispatch path挂载。唯一源码静态检查用例include_str相对路径从mod.rs改manifest绝对dispatch/mod.rs，保证仍检查同一文件、assert不变。跨层集成挂载明确文档，未扩大production/private可见性。S3统一test no-run31858，日志/tmp/platform-refactor-r8-s3-split-compile.log。


S3split编译通过1m36s；fixedSSE3/0 5.07s、golden2/0 .29s（48fixtures）、support37/0 .05s。清旧oracle独占test wrapper/零caller normalize桥后正式Clippy发现生产cfg遗漏：此前合并gateway/entry重复use时误留#[cfg(test)]，test目标掩盖而非test缺DispatchRequest/PreparationCache。改为无条件原生产类型导入，不改运行函数；原Clippy exit101日志保留/tmp/platform-refactor-r8-clippy.log，S5重新门禁。


S5Clippy551≤R0 598（159buckets）31.37s通过；252Rust冻结/tmp/platform-refactor-r8-s5-source-hashes.json。随后正式默认完整矩阵39770，日志/tmp/platform-refactor-r8-default-full.log，专用PG/Redis15、强制存储、单线程、jobs1；源码不动。UI回归独立运行。


UI179/0 1.197s、Vite3.97s通过。全量只读不变量审计：R7实际1408旧tests全部配对保名/无新增缺失；6810旧assert全保→6832（+22在2SSEfixture），12modeltests原item字节同、419拆分item全保。13ignored仍13，仅CPU手动说明随legacyselector退役变更；54资产原字节同，252S5冻结0漂移。默认完整仍运行，无新源码改动。


S5默认完整1373/0/13通过545.78s，exit0，无新增失败。接着串行无默认矩阵91327，日志/tmp/platform-refactor-r8-nodefault-full.log；源码保持252S5冻结不动。


S5无默认完整1373/0/13通过614.11s，exit0，双矩阵均无失败。随后独立timing8集合及格式check8181，Redis14专用测试口径同R7最终集合；路径/类型/算法源码不动。
