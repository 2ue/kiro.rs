# G1 导入目录自然键与内存归一不一致

2026-12-04，只读审阅。未修改源码、未Cargo、未DB/HTTP。依据当前未提交worktree；行号为审阅时位置。

## 判断

应在G1收口前拒绝同平台归一后的重复/空模型ID。当前目录/价格配置入库自然键取原字符串，内存snapshot加载却归一化后作为map键，会导致数据库两行在内存折成一行，modelCount、价格和实际可见目录不一致。两平台同名本来合法，不能一并拒绝。

## 最小例子

同一v2包的modelPricing或manualModels含：

```json
[
  {"platform":"gemini","model":"models/Foo"},
  {"platform":"gemini","model":"foo"}
]
```

补足各自必需字段后，当前raw自然键分别gemini:models/Foo和gemini:foo，数据库复合主键也不同；内存都归一为foo，后者覆盖前者。单行`{"platform":"gemini","model":"models/"}`原字符串非空，能过raw校验，但归一后空，被load忽略。

Claude保持原有trim+to_ascii_lowercase，不新增去models/规则；例如Claude Foo与foo也应按既有内存键判重复，不改变算法。Gemini按trim+ASCII小写+去models/。

## 具体链路

- `src/admin/config_transfer.rs:322` 的 compare_packages/index 在 `:325–332` 直接以原model构造`platform:model`，未走平台归一。normalize_package在`:365–392`目前只默认platform。
- `src/storage/postgres/config.rs:657` 的validate_configuration_catalog_rows，`:669–676`以原model过滤空白并插入(platform,raw_model)集合。
- 两套配置SQL将原model落库：`src/storage/postgres/config.rs:239`与`:255`，第二套同`:495/:513`。
- 内存模型加载 `src/models/catalog.rs:96` →sanitize→map collect `:104–110`；sanitize用平台归一，重复键覆盖。
- 内存价格加载 `src/billing/catalog.rs:171`，`:182–186`先归一再HashMap insert，空ID丢弃、重复覆盖。
- 统一已有helper `src/models/catalog.rs:387 normalize_model_id_for_platform`；Claude委托common/model_id原trim+lower，Gemini额外去models/。不要另写第二套归一规则。

## 最小修补建议

1. 对导入价格集合与目录集合分别计算`(platform, normalize_model_id_for_platform(platform, raw_model))`，归一后为空或重复即报错。两集合之间无需互斥（同一个模型应能同时有价格和目录）。
2. 在admin normalize_package/validate路径加入此校验，使dryRun早拒；在storage validate_configuration_catalog_rows保相同最终兜底，覆盖离线迁移/直接存储caller。
3. compare_packages自然键也使用归一model，避免当前库规范行与包里的等价表示被显示为delete+add。若本轮仅选择拒绝重复、允许单个非规范model，则不能宣称完整规范化往返：单个models/Foo落库后依然只有内存foo。更一致的做法是只对Gemini入站模型行写回规范model，再preview/apply/SQL使用同一份对象；Claude至少保旧写入边界，避免无必要重写已有历史数据。
4. 若不准备改变已接受的单行raw存储语义，明确报告此边界，并要求新接口只接受规范Gemini ID；不能静默接受归一后空ID。

## 最小有意义测试

- 同平台`models/Foo`与`foo`在价格/目录分别拒绝。
- 同平台`Foo`与` foo `按各平台既有归一判重复。
- Gemini `models/` / ` MODELS/ `拒绝。
- Claude `models/foo`与`foo`仍是两个不同ID（不擅自增加Claude前缀剥离）。
- Claude foo和Gemini foo同时保留，v2往返不相互覆盖。
- 若选择写回Gemini规范ID：preview→apply→export再次preview无变化、数据库/内存modelCount一致。

此报告给出源码推导的缺口，不声称已执行失败复现或已修复。

## 修复后复核（2026-12-04，G1 S2冻结期间）

主代理已落实Gemini的严格规范ID入站边界：normalize_package与storage validate均拒绝空规范ID或原值不等于归一值；因此models/Foo、Foo、空白变体、models/均在SQL写入前拒绝。compare_packages的Gemini自然键按同一helper归一，重复canonical键拒绝；Claude仍用原自然键和既有存储边界，本轮不扩大Claude规则。两平台相同规范model仍合法。

新增admin测试v2_catalog_keys_match_memory_normalization与storage测试configuration_catalog_rejects_gemini_alias_and_empty_canonical_keys均已在源码中确认，覆盖上述反例与合法foo。本子代理未运行测试；S2动态证明由主统一验证。原报告的问题作为历史发现保留，此次G1新增Gemini路径的缺口按源码复核已修复，没有剩余G1目录/价格阻断发现。

源码hash与逐项静态事实：/tmp/platform-refactor-g1-normalization-recheck.json；本轮未改源、未Cargo/DB/HTTP，未触碰S2源码冻结。
