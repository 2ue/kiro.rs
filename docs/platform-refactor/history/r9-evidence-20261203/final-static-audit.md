# R9 最终独立静态审计

结论：**静态审计通过**。基线为 R8 `7f7a712d`，最终按 S2 冻结清单检查260个源码/SQL文件（250 Rust（src 249 + tests 1）+10 SQL），零漂移；冻结集合与当前src/tests中的Rust/SQL集合完全一致。S1→S2仅 `src/shaping/legacy_tracker_test_support.rs` 改为既有公开 `platform::adapter`。

## 旧测试和保护资产

- 1408个旧测试全部一对一保留，当前仍1408，无缺失、新增、属性或ignore变化。1406个原函数body逐字节相同，1406个逐令牌相同；另2个仅gateway→usage导入路径或171fixture include定位的机械迁移。
- 旧测试6704条断言全部逐令牌、逐顺序相同；全源码6832→6832条断言，多重集合无旧断言缺失。**没有使用R8旧差异豁免，也没有重写旧断言的路径、数值或顺序。**
- 58个保护资产逐字相同：48 usage golden +5 snapshot（含R8新增gzip）+5 CI/test脚本。五脚本为两enforce、run-tests runner、runner test、timing runner；其它CI脚本/基线数据亦逐字不变。
- 171真实响应fixture维持81569B，SHA256 `da96d6b9ca4968e35dd5edc87daba52b28ac81b7c12f99252ed69ddc4520d92e`。

## usage归属与语义

`select`、`snapshot`、`apply_patch` 从common移入dispatch/capture；`parse`、`as_str`归纯契约。这五函数以及tokens/read_usage_patch/read_raw_patch的body逐令牌相同。旧5个upstream测试及codec的raw_patch测试均迁入dispatch，body/断言完整。

新UsageCodec接受只读Value并返回UsagePatch，不接收/返回ObservedUpstreamUsage；Claude codec无Observed状态依赖、capture锁或dispatch调用。slot顺序保持 `/usage`→`/message/usage`→`/delta/usage`→`/data/usage`→`/response/usage`。旧临时candidate仅六字段全None时保持usage=None，因此旧candidate.usage.is_some等价于新六字段any(Option::is_some)，包括Some(0)。首个有效patch仍只对真实累计应用一次；全None为no-op。负值/字符串/null的原tokens处理、TTL证据失效和饱和加法均保持。

JSON解码次数保持。**字段读取次数有明确收紧**：旧首个有效slot曾读取两次（临时candidate、真实累计各一次），新只读取一次并复用patch。stream原capture锁表达式1次，新仍1次；纯读patch移到锁外、原累计留在同一锁内，无新增锁、await或双锁嵌套。累计仍先于debug、零修复、掩错及投影；nonstream仍先于stop/model读取与sanitize。此结论来自静态顺序和状态变换，不代替主代理动态验证。

## storage与门禁

直接从git基线提取SCHEMA_SQL及九cleanup原raw字节，与实际应用的10个SQL资源逐字相同。实际两个Rust文件与已审candidate逐字相同；独立重跑展开审计58函数，除允许的行解码器替换外无变化，其余cleanup raw SQL多重集合逐字同。28字段类型/顺序与全部领域转换相同，负值继续钳零，Nullable和usize cast保持。schema checksum不变；cleanup原字节约束不冒称migration checksum。

.gitattributes仅匹配九个完整cleanup资源路径，值精确为 `whitespace=-blank-at-eol,-blank-at-eof`，没有通配、全关闭或schema例外。持久列stop_reason仍原样存在资源，报告没有把它伪称成已删除的协议字段。

独立执行两enforce均exit0、0violations，检查脚本字节同R8，未改allow/ignore/扫描规则。

## 证据

- `summary.json`：结论与计数。
- `test-invariants.json`、`source-inventory.json`：1408测试、逐断言、58资产、171fixture、S2冻结逐项结果。
- `architecture-storage-enforce.json`：函数body、codec边界、锁与处理顺序、已应用SQL、属性与两enforce输出。
- `storage-independent-audit.json`：从git基线对当前Rust/SQL做展开审计及28转换。
- `storage-base-sql-byte-check.json`：直接git基线原raw与当前资源逐字核对。
- `check-module-deps.log`、`check-protocol-literals.log`：本次两enforce原输出。

本子任务未Cargo、未Rust测试、未访问DB、未改repo，只写本/tmp报告；编译、真实PG与完整动态门禁由主代理执行。
