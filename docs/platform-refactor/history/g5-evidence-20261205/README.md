# G5本地证据

`logs/`保留统一编译、定向PG/Redis、原失败与复核、Clippy、check/build及前端合同验证日志；`runtime/`保留各轮HTTP完整脱敏响应与生命周期报告，包括原工具失败和Dashboard20秒超时。

当前成功HTTP为 `e25c8adc9cda`：254检查无失败，非空AccountRisk None4/Some2、raw/reported计数同样4/2；fixture清理与停服后namespace/schema/业务Redis全部通过。最终候选SHA `e722705551f4de1a8930735aed61ca7481afd6d7c6764ec1cb1e1f8d40ae2981`。

`source-hashes.json`冻结最终Rust/SQL/Cargo来源，`manifest.json`列原字节SHA与gzip归档。真实worker进程重启仍在专项补证，双完整与客户端/负载留G7，不提前冒称全目标完成。
