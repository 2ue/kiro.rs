# R9 S3 独立静态增量审计

结论：**S3静态审计通过**。S2→S3仅12个预期Rust文件变化，两批候选实际应用与候选字节相同；反向patch重建12个S2基线后，逐个SHA256与S2冻结匹配。S3清单260文件范围完整、最终零漂移，清单SHA256 `3cb1f3c073fef37af790b831072015a2fe011a0dac62ec930dd917eda552257d`。只读repo、只写/tmp，未Cargo/测试/DB。

## 测试与资产

S2→S3变化文件中的旧测试body、属性和全部断言逐字节/逐令牌顺序保持。重新以R8 `7f7a712d`独立全量核对：1408旧tests全部一对一，旧test6704断言及全源码6832断言保持，无缺失、断言变更、属性或ignore变化。没有R8旧差异豁免。58保护资产与81569B/171条真实usage fixture逐字相同。

保护集以外唯一CI数据变化是 `scripts/ci/clippy-baseline.json` 的 `dead_code | src/accounts/mod.rs` 从4收紧至2；没有增加允许总数、修改runner/checker或旧测试断言。报告没有把它误称为所有CI文件逐字相同。

## 12文件委托精确语义

flow7文件：将准确delegate规则内联并移除新增trait声明/实现后，七个整文件原token与S2相同，仅忽略格式空白/注释/闭定界符前可选尾逗号。标准流keepalive复用Claude原常量，原bytes逐字相同；event-name过滤精确Some("ping")，不大小写折叠、不看body，classifier/message-start仍在前。candidate镜像短路完整归Claude，fallback body使用原顶层get_mut("usage")，无delta/is_object/NULL策略扩张。所有锁位置与处理顺序保持。

debug3文件：将payload_type与upstream_request_id方法内联并去新增trait后，整文件token与S2相同。header仍request-id→x-request-id→anthropic-request-id，先选首存在再to_str；首头空或无效不继续fallback，最终caller仍unwrap_or_default。两个payload reader仍or_else首次有效type选取、同请求adapter、map分配String；解析、采样、限额及锁位置未重排，历史诊断字段anthropicRequestId保留。

admin2文件：Claude静态注册唯一Generate仍/v1/messages，将其真实声明值内联后两文件token还原S2。preview维持normalize_route→同adapter路径选择→/v1根别名→其余prefix直接拼接，随后仍同adapter.preview；scenario保原prefix字节拼接及原过滤/去重/顺序，没有修正历史重复斜线/v1。仅新增缺失Generate声明时显式错误；当前Claude静态声明证明分支不可达，未声称任意未来adapter行为相同。

## 扩展扫描闭合

按八core目录119文件冻结扫描范围，102个非测试文件去除完整cfg(test) item后扩展检查字段、JSON path、event/ping、平台名/模型/入口路径。四flow+两payload+request-id+两Generate调用全部转平台（报告按8类闭合项记录），已知未闭合命中为0。两enforce独立执行均exit0、0violations，checker规则未改。

余219个宽词表命中逐类记录为中立PG/Redis持久列/平台约束、配置/自有DTO、SSE通用线格式、历史账单endpoint归组/过滤、隔离demo样本、管理合成预览默认模型示例。保留这些值不等于新增Claude响应字段判断；default_model仍是旧管理API合成预览默认输入，未重新定义预览默认值。`zero_usage_route::repair_sse_event`整体cfg(test)，delta/usage仅在测试兼容helper；生产fallback顶层lookup已归codec。扫描是扩展词法+人工职责判断，不宣称任意字符串程序证明。

## 验证边界与文件

S2默认/无默认1373/0/13、timing8/0仅主提供的中间版本证据，本报告不迁用为S3动态验收。S3仍需主统一最终编译与必要门禁。

- `summary.json`：结论、S3冻结及门禁摘要。
- `s2-s3-incremental.json`、`s2-reconstruction.json`：12文件冻结/候选反还原与测试断言结果。
- `flow-exact-delegation.json`：7文件准确内联token证明。
- `debug-path-exact-delegation.json`：header顺序、payload/path精确委托。
- `test-invariants.json`、`source-inventory.json`：R8→S3全旧tests/assert/58资产/171fixture。
- `core-production-literal-scan.json`：119文件hash、102生产扫描、已知闭合及余项分类。
- 两 `check-*.log`：本次enforce原输出。
- `artifact-hashes.json`：顶层报告hash，供归档验证。`baseline-s2/`与Python脚本仅审计重建中间资料，按需保留不必全入仓。
