# 最终验证收据（发布元数据变更前）

本次完整验证针对同一运行逻辑快照。Rust/Cargo/config逐文件集合SHA256为`bfa07924ea5b0452afcabc1bf5d9bd847069808b9d473fbb0d6178678f6eea7c`，start/end manifest逐项一致。所有原文和凭据留在本机ops，不进仓库。

| 验证 | 实际结果 | 本地证据 |
| --- | --- | --- |
| Rust默认特征全部targets | 3541 passed、0 failed、21既有ignored、0 filtered，1177.17s；loadtest另31 passed、0 failed，3.96s | `/root/ops/kiro-pool-screening-research-20261206/full-default-owner-v8.log` |
| Rust无默认特征全部targets | 3541 passed、0 failed、21既有ignored、0 filtered，1213.22s；loadtest另31 passed、0 failed，3.67s | 同目录`full-no-default-owner-v8.log` |
| PostgreSQL/Redis | 独立测试PG59364/Redis59365，`KIRO_RS_REQUIRE_STORAGE_TESTS=1`，没有因缺存储环境跳过 | 同目录`run-isolated-rust-tests.py`与上述日志 |
| raw E429→Local400真实组合 | 12实例完成，typed metadata/unsupported media/大于4MiB图片 × 流/非流 × fee开关；真实E1/L0、原429/raw、三ID、最终错误/账单一致、真实KeyLimiter一次 | 同目录`global-pre-usage-owner-v8.log`，106.51s |
| 全局调度与费用所有新增回归 | 全部包含于最新完整suite：选号后gate、同侧重选、双向单侧fallback、禁回流、真正target429/502/streamerror、Off与Observe、Legacy省略保留、admin null400、并发patch、取消/lease与MCP工具副作用、raw非零费用及KeyLimiter | `typed-control-consumers.md`、`fee-terminal-owners.md`与完整suite |
| Clippy固定工具链 | Rust1.92.0、736 warnings，仓库基线允许849，无新增超限bucket，未提高baseline | 同目录`clippy-owner-final-v8.log`，exit0 |
| 格式/差异 | cargo fmt check与git diff check通过 | 本轮工具收据 |
| UI逻辑/类型/生产构建 | 120 passed、0 failed、0 skipped；tsc和production build通过 | 同目录`ui-final-source-verification.json` |
| UI浏览器保存 | 8 checks、5次实际runtime PUT、无page error；完全synthetic API，无生产读写；180份源码/config hash与当前一致 | 同目录`ui-global-policy-browser.json`、`ui-final-browser.log`及UI验证JSON所列路径 |
| 既有ignore完整比对 | baseline21/current21；新增0、移除或修改0；operator corpus、release性能、timing保持原注解 | 同目录`independent-pool-scope-audit/显式忽略项与基线对照.json` |

中间失败全部保留，没有通过修改生产调度来满足错误fixture预期：原stream502合法第3次send保留；Admin PG bridge夹具移到合适runtime；raw oversize假服务器Bytes默认2MiB先413的判断已更正，只fixture body limit与原业务50MiB一致。费用重复额度、目标0send终因覆盖和raw parse/media早退则是真正修复，并且均有真实wire/usage/Redis增量回归。

最新原始清单为本机`global-owner-final-v8-start-manifest.json`和`global-owner-final-v8-end-manifest.json`。后续发布308只允许Cargo package版本元数据变化；需独立版本检查/编译和src/UI运行逻辑hash不变证明，GitHub workflow最终仍要求同commit完整CI质量门禁。此收据不表示已推送发布标签或已部署K1。

## 独立结论与308元数据

独立审查已明确`APPROVED_FOR_REVIEWED_RUST_SOURCE`，绑定上述BFA运行逻辑快照。审查者只读源码/日志/指纹并独立核验，不冒认亲跑测试，收据`independent-pool-scope-audit/Rust最终独立审查结论.md`与`最终审查状态.json`。

父线确认发布顺延0.0.308；具体代码差异仅Cargo.toml与Cargo.lock的本包version各一行，依赖图与Rust/config/UI源码字节不变。`version-308-metadata-review.json`列全部差异和UI180文件一致证明，`check-release-version.mjs v0.0.308`通过。实际版本编译exit0且`--version`输出`kiro-rs 0.0.308`，日志保存在`version-308-build.log`，最终metadata独立复核收据与原批准一并保存。镜像CI仍按同最终commit完整门禁决定发布，不绕过。

308元数据最终独立结论为`APPROVED_METADATA_ONLY_0_0_308`，收据`independent-pool-scope-audit/0.0.308版本元数据独立复核.md`和`0.0.308元数据最终状态.json`。审阅确认两个Cargo仅本包version行变化、无依赖变动、Rust/config与UI180文件均与已测源码一致，实际版本构建输出正确。
