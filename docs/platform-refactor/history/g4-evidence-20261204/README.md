# G4本地证据

当前结论见[G4验收](../g4-verification-20261204.md)。

- `logs/`保存全套、首次失败、定点复核、时序、最终定向、Clippy/check/build和两checker日志的gzip原字节。
- `log-manifest.json`记录未压缩原文SHA256与归档路径；不含可执行二进制或编译缓存。
- `source-hashes.json`是最终G4源码/Cargo冻结；`post-full-suite-changes.json`明确最后全套之后的夹具/readiness与lint变更，不将旧freeze误当最终源码。

最终实际门禁与原失败均保留；synthetic fixture、真实本地PG/Redis和真实上游录制的范围不混用。G3双账号/官方目录与G7客户端/负载仍按各自门禁核销。
