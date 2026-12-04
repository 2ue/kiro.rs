# G2 本地验收证据

权威结论见[G2验收](../g2-verification-20261204.md)。gates含原日志可逆gzip；static含270源码冻结与零漂移、旧资产、独立审阅；runtime为实际378项HTTP检查与六清理脱敏摘要；tools为可复查runner与G1权威生命周期来源。

默认/无默认完整各1449/0/13，时序8/0，Clippy573≤598，UI184/0与构建通过。候选SHA `7540d4a24f0a11c8654c9aead72375c7fa606a72c174a21eb9da4475708347c7`。工具104项静态自检不计动态检查；真实Gemini录制/SDK未运行。

中间S1默认1448/0/13后发现两处管理尾项并修复，S2首次编译被中断无结果，最终同源两完整均通过。过程见[检查点](../g2-implementation-checkpoints-20261204.md)，不把中间结果冒称最终。所有临时raw已清，保留容器/共享target供后续复用。

manifest.json记录本目录除自身以外所有文件SHA256。脚本历史绝对路径供原环境复查，仓库工具若另起运行须显式repo/binary/hash/output；不要自动编译或连接真实上游。
