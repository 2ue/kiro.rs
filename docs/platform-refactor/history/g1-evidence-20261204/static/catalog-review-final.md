# G1目录/价格集成最终只读审阅

2026-12-04；独立worktree feat/platform-refactor，基线693be254，当前未提交G1集成差异。只读源码与git差异，未改源、未Cargo、未DB/HTTP；动态通过状态须以主代理的真实报告为准。

## 判断

目录/价格平台分区在内存、PostgreSQL、app hydrate、账号promote及两个GET目录查询已接通，未发现跨平台同名互相覆盖或同步删除泄漏。发现一个应在G1收口前修复的数据一致性缺口：导入自然键按原model去重，内存按归一model建键，允许同平台两条等价ID落库后折叠。详细证据与最小补法见 `/tmp/platform-refactor-g1-normalization-review.md`，已立即告知主代理。本报告不冒认该缺口已修复。

## 已核实的接入

- `common/contracts/models.rs` 的ModelCapabilityItem与`billing/catalog.rs`的ModelPriceItem平台缺省Claude。价格4个Option档位字段序列化None不增加旧字段；条目platform为计划要求的新字段。
- `billing/catalog.rs`、`models/catalog.rs`以Platform持有独立子快照。混平台status拒绝；显式load空models清空目标；旧load空模型忽略保旧行为。
- `postgres/catalog.rs`所有目录/价格查询、UPSERT、同步清理、manual删、seed删和promote带platform；ON CONFLICT(platform,model)。同步元数据Claude保持default，Gemini用gemini。同名跨平台分别返回；Gemini发现不捏造Claude200k/64k上限。
- `app/stages.rs:306`先加载Claude旧路径，随后`:315` Gemini价格，模型在Claude seed refresh/merge后再单独load Gemini。Gemini不经过Claude seed merge。
- `admin/service.rs:1360` promote读取真实账号平台，SQLpromote/load/内存hydrate均按pool.platform。
- `admin/handlers.rs:698` ModelPlatformQuery与两个GET目录handler取platform，service对应status_for_platform；unknown值由serde拒绝。缺省目前为Claude，是保旧G1行为；08第7节最终“缺省全部”的管理语义仍待G5，不能把G1 API当最终G5验收。
- `admin/config_transfer.rs:365`接受v1/v2，v1补条目Claude并计数，v2缺platform拒绝；配置apply后逐平台load/刷新，空status清本分区。
- `storage/postgres/config.rs`两条配置事务SQL携带platform、4tier列和复合冲突键；整体配置替换全量删除价格是包替换语义，不是单平台同步泄漏；手工目录删的来源范围保持旧语义。
- `legacy_import/export`保持旧离线格式版本，不与管理配置包v2混淆；目标SQL补Claude与复合键。

## Claude算法与tier边界

- 无阈值estimate继续原五项加法顺序，写入1h派生逻辑未改；memory旧API仍Claude，别名候选仍Claude PricingSource/model_rules。所有外部literal新None不改变旧数字。
- 比较阈值使用max(input,0)+max(read,0)的i64和，严格`>`，等于阈值低档；不计cacheCreation，按约定。
- 只新增input/output/read三项高档价，缺任一项回其基础价；四Option不涉及cacheCreation高档价。
- validate拒绝基础/高价NaN、无穷、负数，拒绝非正阈值及高价无阈值；Gemini配置导入额外拒绝非零写价，避免清零掩盖错误配置。
- Gemini prices在load/sync/manual归一时两写价0，estimate_for_platform也不计写入；未来G4仍须保证usage写入恒0回input，这一层零计费不是整形完成的证明。
- effective_for_usage返回对应档位已解析price，并清除tier元数据，便于G4成本floor取当前价；跨阈值补量不能只在循环前解析一次。

## 当前必须留给后续阶段的显式平台调用

以下目前仅Claude入口可达，不是G1跨平台串流实证；在G4启用Gemini前必须接完：

| 路径 | 现状/需要 |
|---|---|
| gateway/request_entry.rs:167–176 | resolve/max_output仍旧Claude API；改state.adapter.platform显式查询 |
| gateway/local_endpoints.rs:52/72 | 列目录仍status()，Gemini要status_for_platform |
| dispatch/usage_projection_route.rs:104 | prompt cache capability仍supports_prompt_caching_for(Claude)，需按facts.platform |
| shaping/projection.rs:193 | pricing lookup旧API；投影上下文须携platform |
| shaping/cost_floor.rs:121/124/268/364/373/389/395 | 成本估算旧API，Gemini要平台估算与input/read能力分支 |
| billing/account_billing.rs:172/199–201 | BillingInput没有platform，三个estimate旧API；G4加入明确平台而不是按模型猜 |
| admin/service.rs:2600+ sync/manual/discover/adopt/delete | 多个仍Claude旧API；G5增加platform/缺省全部同步与对应校验 |
| admin/management.rs:501 | listed更新仍Claude状态；G5平台化 |

registry仍只注册Claude，registered_adapter(Gemini)=None；以上不会在G1伪装成Gemini适配器。G2不要为了挂路径把Gemini映射到Claude。

## 验证范围

本子代理实现新增11测试，rustfmt和diff-check已通过；SQL占位符静态核对不等于实际PG验证。本轮只读审阅没有重复执行这些检查或测试。主代理需用统一编译/专用PG报告证明：同model双平台、互不删除、同步状态独立、配置v1/v2真实HTTP往返、阈值-1/= /+1，以及canonical ID修复回归。旧golden不得因新增管理字段而弱化。

## 修复后复核（2026-12-04，G1 S2冻结期间）

主代理已落实Gemini的严格规范ID入站边界：normalize_package与storage validate均拒绝空规范ID或原值不等于归一值；因此models/Foo、Foo、空白变体、models/均在SQL写入前拒绝。compare_packages的Gemini自然键按同一helper归一，重复canonical键拒绝；Claude仍用原自然键和既有存储边界，本轮不扩大Claude规则。两平台相同规范model仍合法。

新增admin测试v2_catalog_keys_match_memory_normalization与storage测试configuration_catalog_rejects_gemini_alias_and_empty_canonical_keys均已在源码中确认，覆盖上述反例与合法foo。本子代理未运行测试；S2动态证明由主统一验证。原报告的问题作为历史发现保留，此次G1新增Gemini路径的缺口按源码复核已修复，没有剩余G1目录/价格阻断发现。

源码hash与逐项静态事实：/tmp/platform-refactor-g1-normalization-recheck.json；本轮未改源、未Cargo/DB/HTTP，未触碰S2源码冻结。
