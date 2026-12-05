# G7 证据入口

最终结论见[验收记录](../g7-verification-20261205.md)。本目录约3.7MB，仅保存显式选择的文本、结构化摘要、原字节gzip和哈希，不含二进制、依赖、编译缓存、真实凭据或原始capture。

| 目录 | 身份与用途 |
|---|---|
| [final](final/INDEX.md) | 最终5804候选；140项，约1.23MB。[总表](final/FINAL-REVIEW.md)、[状态](final/FINAL-STATE.json)、[manifest](final/manifest.json)为入口 |
| [pre-runtime-gates](pre-runtime-gates/INDEX.md) | 修前96d8候选的全套、SDK/CLI和首次失败历史；不能替代新候选 |
| [full-first-fail](full-first-fail/INDEX.md) | full d原34/38PASS与四FAIL、usage和清理 |
| [full-runtime-fail](full-runtime-fail/INDEX.md) | full g原37/38PASS、runtime500和观测补修；不能替代新候选 |
| [pre-runtime-modes](pre-runtime-modes/INDEX.md) | 修前defaults/quick原字节证据 |
| reviews/ | 配置阻塞和时序夹具发现、实施、只读复核报告 |

每包manifest记录source与archive的SHA、大小和转换方式。原字节gzip解压后必须等于source SHA；结构化摘要或脱敏转换不声称等于原报告字节。已清理capture只保留原关联摘要/hash，不声称重新读取。旧baseline只作比较参考。

最终335文件冻结记录包括双完整后仅ignored恢复测试setup变更的边界。B15 CLI两个FAIL、G3真实录制、G4官方目录、usage零丢失及发布条件仍未满足；此证据包不代表全部G7通过。
