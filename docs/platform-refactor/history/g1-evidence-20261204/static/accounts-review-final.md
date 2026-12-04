# G1 账户六写路径及严格调度边界：最终只读审阅

结论：前轮两个具体缺陷已修复；本轮在当前worktree未发现新的G1阻塞缺陷。仅静态源码追踪，没有编辑源码、Cargo、测试、DB、HTTP或服务操作。不能把本审阅替代主代理正在进行的真实门禁。

## 前轮修复复核

1. 未保存模型发现：DiscoverAccountSupportedModelsRequest已有显式platform。discover_account_supported_model_ids先以已保存账号平台或请求平台确定目标；已有账号传不同平台拒绝；registered_adapter在生成URL和发送前检查。缺省认证使用default_auth(platform)，显式bearer保留。probe.platform被设为目标平台，URL、headers、parse_discovered均使用同一平台protocol。G1 registry只有Claude，故Gemini已保存/未保存发现都在外连前返回未启用，不再误构造Claude探测。
2. 账号模型提升：服务调用promote_account_models_for_platform(pool.platform,...)、load_model_capabilities_status_for_platform以及load_persisted_status_for_platform；不再写入/刷新Claude wrapper。当前同名双平台目录持久化门禁由主负责。

## 六条写路径追踪

| 路径 | 入口与最终校验 | 静态结果 |
|---|---|---|
| 创建 | handlers::create_account → service::create_account → PostgresStore::create_account_with_secret_policy | CreateAccountInput平台相关默认；store先validate(platform/auth/header/beta)，SQL显式bind平台；已接入 |
| 更新 | handlers::update_account → service::update_account → update_account_with_secret_policy | 先读current，显式不同platform拒绝；合并最终auth/header/beta再validate；UPDATE不改platform；已接入 |
| 批量编辑 | 前端account-batch逐条PUT同更新API；无绕过式后端批量写接口 | 每账号最终组合与平台不可变规则同上；跨平台UI字段限制属于G6，未宣称完成 |
| 账号导入 | 前端account-import逐条POST创建；CLI legacy_import迁移CreateAccountRequest并validate_account；replace_configuration_transaction再次validate | missing platform补Claude；Gemini缺auth按平台默认；非法组合拒绝；旧库导入按name匹配既有账号时平台不可变；事务失败回滚 |
| 复制 | copy_account → create_account_unmasked | 跨平台auth重置为目标默认、header=generic、beta=false，supportedModels/modelMappingRules清空；同平台保留；最终仍走store validate |
| 配置包导入 | validate_package → replace_current_configuration_transaction | v1默认Claude/v2要求显式平台；CreateAccountRequest解析后同platform_rules validate；存储事务再次validate，按name找到旧账号时拒绝改platform；SQL冲突更新不改platform |

创建反序列化使用Option认证区分缺字段与显式bearer；deserialize_explicit_auth_type在字段存在时要求真正枚举，authType:null也拒绝，避免null当成缺省。unknown/noncanonical platform由枚举/parse拒绝。Claude原十二组合保留，Gemini三认证/generic/beta=false，未发现额外收窄Claude组合。

旧格式替换、当前配置包替换都在写入前构造并校验最终账号请求；两路径SQL用显式白名单，platform显式写入新行，existing(id,name)更新不重置平台。事务内任何错误返回后不会commit，原写入失败不能变成部分应用。前端逐条批量不是全批事务，逐行成功/失败符合现有语义。

## 严格解码与dispatch边界

- list_account_eligibility读取platform、auth、header、beta，parse_known后调用platform_rules::validate。配置非法仅排除该账号，其他健康账号保留。
- list_dispatchable_accounts用account_from_row_with_policy(strict_dispatch=true)，不采用管理端compatibility defaults；平台组合、枚举、URL、key、revision、并发、数组结构均校验。管理端宽松读取不用于授予dispatch资格。
- snapshot静态加载调用list_account_eligibility；权威加载调用list_dispatchable_accounts。按platform分桶，selection和lease还有pool.platform==请求platform显式防线，Claude入口不会因Gemini模型名选择Gemini账号。
- G1 registry仍只含Claude；registered_adapter(Gemini)=None。gateway只遍历已注册适配器挂载，Gemini入口尚未注册，无请求进入Gemini dispatch。没有发现把Gemini enum自动fallback为Claude adapter的新生产路径。
- status按pool.platform分组读取Redis运行态，不需要adapter(Gemini)，已持久化Gemini账号不会仅因未注册适配器在状态读取时panic。
- malformed_account_rows测试要绕过新DB组合CHECK制造坏auth夹具，属于测试隔离前提变化。只在该测试owned schema移除CHECK，继续保持原eligibility/strict decoder拒绝断言，且最终drop_test_schema，能够分别证明DB与decode防线；生产约束无需放宽。本次没有编辑或执行该测试。

## 明确保留的后续边界

- G2/G4负责平台化入口、模型精确匹配、协议适配器；G1仅枚举与数据层不能被表述为Gemini真实调用已可用。
- G5/G6负责跨平台管理详情、复制重置清单展示、批量UI字段限制等，当前复制Account返回未列reset清单，不在本次静态审阅冒认完成。
- 两配置替换路径写入supported_models原数组，而单账号store创建/更新会归一；完整Account读取会按平台归一、轻量eligibility保原数组。G1没有Gemini入口，此处未构成已启用路径的阻塞；G2/G4接入Gemini exact模型过滤时应统一入口归一/候选归一并覆盖models/前缀与大小写，避免与轻量快照不一致。没有以此虚构当前协议失败。
- 实际更新平台拒绝、跨平台复制重置、配置包preview/apply/导出及双平台同名目录隔离，仍以主代理PG/HTTP门禁为准，本报告没有动态PASS。

## 审阅时文件SHA

```json
{
  "src/accounts/requests.rs": "79f09e0f133e0c60035a0edfff7610eebc21406e65cd9dbcdb52162a92e7503f",
  "src/accounts/platform_rules.rs": "53461b472ff7f58c921ee6957dbba27d32bda120f510ad160e48fdadc2185e78",
  "src/storage/postgres/accounts.rs": "9e8f873099579498f425ff51a8e56dd2683fcd38aea042c08e48d50331fa9b5f",
  "src/storage/postgres/config.rs": "44ead3c959ce0a067a1194f5eb2bacdf946e3fa0c1c703a30b747831b6851ab7",
  "src/admin/service.rs": "490b18d31e6828c24cf106d0290fbb40e4dec2925b817cc7b570ed9d23425474",
  "src/admin/types.rs": "3f829991e5a9cd6175b07d3f87d7c8c7cc8f7f2ea21a6f245d1676a613ee3ea2",
  "src/admin/config_transfer.rs": "58692ebacf41cac997719fb514c54c1abeb44b1f6df49025771dd1992e82d316",
  "src/migration/legacy_import.rs": "8e5987d113d8e2921ee07f11335a5ed09a968a811b3cd96e99631e09fea7841d",
  "src/platform/registry.rs": "3e2a28423905d8e5a9a949f8dcdde11775690a69feacd09f22ff794fcf19d3c5",
  "src/dispatch/snapshot.rs": "a81393f4bbbddf48a959ee282c513a6822cab9d35bdcadedb80c7b5fc80a9f2c",
  "src/dispatch/selection.rs": "f650d51f8cdd56aa9b1d9c5e3bfc81bb4f2c99a223979cb5204a9b490b428ecc",
  "src/gateway/router.rs": "5a7a97993cd4a99d40e35200ca8b68cdc18df8f04ddc09bcade65aeb7096a910",
  "src/admin/handlers.rs": "099c057c94ddef45c0089e0b6c594e8aef8b23f4d18615dfd1d2e96afa87f341"
}
```
